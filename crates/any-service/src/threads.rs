use std::fs;
use std::path::{Path, PathBuf};

use any_config::Config;
use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};
use any_protocol::status::Status;
use any_store::DeviceStore;
use any_workspace::{WorkspaceError, clone_thread, remove_clone};

use crate::error::ServiceError;
use crate::sync::{SyncReport, sync_once};
use crate::{LAST_SYNC_ERROR, LAST_SYNC_OK, SYNC_GATE, locked};

/// Thread operations for one device. Owns the device store.
///
/// Creating a thread takes three steps: [`Service::start_thread`] saves it as `cloning`,
/// [`PendingThread::clone_repo`] makes the clone, and [`Service::finish_thread`] saves the
/// result. Only the first and last step touch the store, so the slow clone can run while
/// other requests use the service.
pub struct Service {
    store: DeviceStore,
    device: DeviceId,
    clones_dir: PathBuf,
    twig_token: Option<String>,
    config: Config,
}

/// A thread whose clone is still to be made. See [`Service::start_thread`].
pub struct PendingThread {
    thread: Thread,
    branch: String,
    twig_token: Option<String>,
}

/// A sync that can run without the service, on its own database connection.
pub struct SyncJob {
    config: Config,
}

impl Service {
    /// Opens the device store described by `config`, creating directories as needed.
    ///
    /// # Errors
    ///
    /// Returns an error if the data directory or database cannot be created or opened.
    pub fn open(config: &Config) -> Result<Self, ServiceError> {
        fs::create_dir_all(config.home())?;
        let store = DeviceStore::open(&config.database_path())?;
        let device = store.device_id()?;
        Ok(Self {
            store,
            device,
            clones_dir: config.clones_dir(),
            twig_token: config.twig_token().map(str::to_owned),
            config: config.clone(),
        })
    }

    /// This device's id.
    #[must_use]
    pub const fn device(&self) -> &DeviceId {
        &self.device
    }

    /// Saves a new thread as `cloning` and queues it for sync. Returns what is needed to clone it.
    ///
    /// # Errors
    ///
    /// Returns an error if the id cannot be generated, the directory cannot be created, or the save fails.
    pub fn start_thread(&self, repo: &str, title: &str) -> Result<PendingThread, ServiceError> {
        let id = ThreadId::generate()?;
        fs::create_dir_all(&self.clones_dir)?;
        let clone_path = self.clones_dir.join(id.as_str());
        let thread = Thread {
            id: id.clone(),
            repo: repo.to_owned(),
            title: title.to_owned(),
            clone_path: clone_path.to_string_lossy().into_owned(),
            status: ThreadStatus::Cloning,
            owner: self.device.clone(),
            deleted: false,
        };
        self.store.create_thread(&thread)?;
        Ok(self.pending(thread, format!("any/{id}")))
    }

    /// Saves the outcome of a clone. On failure the partial clone is removed.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::CloneFailed`] if the clone failed, or a storage or I/O error.
    pub fn finish_thread(
        &self,
        pending: PendingThread,
        outcome: Result<(), WorkspaceError>,
    ) -> Result<Thread, ServiceError> {
        let mut thread = pending.thread;
        match outcome {
            Ok(()) => {
                thread.status = ThreadStatus::Ready;
                self.store.update_thread(&thread)?;
                Ok(thread)
            }
            Err(source) => {
                remove_clone(&PathBuf::from(&thread.clone_path))?;
                thread.status = ThreadStatus::Failed;
                self.store.update_thread(&thread)?;
                Err(ServiceError::CloneFailed {
                    id: thread.id,
                    source,
                })
            }
        }
    }

    /// Creates a thread: saves it, then gives it a fresh clone of `repo`.
    ///
    /// If the clone fails, the thread is still saved with status `failed`, and the error is returned.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::CloneFailed`] if the clone fails, or a storage or I/O error.
    pub fn create_thread(&self, repo: &str, title: &str) -> Result<Thread, ServiceError> {
        let pending = self.start_thread(repo, title)?;
        let outcome = pending.clone_repo();
        self.finish_thread(pending, outcome)
    }

    /// Starts again a thread whose clone failed: saves it as `cloning` and returns what is needed
    /// to clone it again.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::NotFound`] or [`ServiceError::NotOwner`] as for delete, and
    /// [`ServiceError::NotFailed`] if the thread is not in the `failed` state.
    pub fn start_retry(&self, id: &str) -> Result<PendingThread, ServiceError> {
        let mut thread = self.owned_live_thread(id)?;
        if thread.status != ThreadStatus::Failed {
            return Err(ServiceError::NotFailed(thread.id));
        }
        thread.status = ThreadStatus::Cloning;
        self.store.update_thread(&thread)?;
        let branch = format!("any/{}", thread.id);
        Ok(self.pending(thread, branch))
    }

    /// Retries a failed thread's clone.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Service::start_retry`] and [`Service::finish_thread`].
    pub fn retry_thread(&self, id: &str) -> Result<Thread, ServiceError> {
        let pending = self.start_retry(id)?;
        let outcome = pending.clone_repo();
        self.finish_thread(pending, outcome)
    }

    /// Lists threads that are not deleted, newest first.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be read.
    pub fn list_threads(&self) -> Result<Vec<Thread>, ServiceError> {
        Ok(self.store.list_threads()?)
    }

    /// Returns a sync job for the configured leader. The job opens its own store connection, so it
    /// can run without holding the service.
    #[must_use]
    pub fn sync_job(&self) -> SyncJob {
        SyncJob {
            config: self.config.clone(),
        }
    }

    /// What the leader, the last sync, and the other devices look like from here.
    ///
    /// # Errors
    ///
    /// Returns an error if the store or the configuration cannot be read.
    pub fn status(&self) -> Result<Status, ServiceError> {
        let last_sync_ok = self
            .store
            .state(LAST_SYNC_OK)?
            .and_then(|text| text.parse().ok());
        let last_sync_error = self
            .store
            .state(LAST_SYNC_ERROR)?
            .filter(|text| !text.is_empty());
        let devices = self
            .store
            .devices()?
            .into_iter()
            .map(|(id, name, seen)| (id.as_str().to_owned(), name, seen))
            .collect();
        Ok(Status {
            leader: self.config.leader()?,
            last_sync_ok,
            last_sync_error,
            this_device: Some(self.device.as_str().to_owned()),
            devices,
        })
    }

    /// Syncs with the configured leader once: push the outbox, then pull changes.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::NoLeader`] or [`ServiceError::NoApiKey`] if sync is not configured,
    /// or [`ServiceError::Sync`] if the exchange fails.
    pub fn sync(&self) -> Result<SyncReport, ServiceError> {
        self.sync_job().run()
    }

    /// Deletes a thread owned by this device: removes its clone and records the tombstone.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::NotFound`] for unknown or deleted threads,
    /// [`ServiceError::NotOwner`] for threads owned elsewhere, [`ServiceError::Busy`] while a
    /// clone is being made, or a storage or I/O error.
    pub fn delete_thread(&self, id: &str) -> Result<Thread, ServiceError> {
        let thread = self.owned_live_thread(id)?;
        if thread.status == ThreadStatus::Cloning {
            return Err(ServiceError::Busy(thread.id));
        }
        remove_clone(&PathBuf::from(&thread.clone_path))?;
        self.store.mark_deleted(&thread)?;
        Ok(thread)
    }

    fn owned_live_thread(&self, id: &str) -> Result<Thread, ServiceError> {
        let id = ThreadId::parse(id)?;
        let thread = match self.store.get_thread(&id)? {
            Some(thread) if !thread.deleted => thread,
            _ => return Err(ServiceError::NotFound(id)),
        };
        if thread.owner != self.device {
            return Err(ServiceError::NotOwner(id));
        }
        Ok(thread)
    }

    fn pending(&self, thread: Thread, branch: String) -> PendingThread {
        PendingThread {
            thread,
            branch,
            twig_token: self.twig_token.clone(),
        }
    }
}

impl PendingThread {
    /// The thread's id.
    #[must_use]
    pub const fn id(&self) -> &ThreadId {
        &self.thread.id
    }

    /// Makes the clone. Does not touch the store, so it can run without holding the service.
    ///
    /// # Errors
    ///
    /// Returns an error if git cannot clone the repository or create the branch.
    pub fn clone_repo(&self) -> Result<(), WorkspaceError> {
        clone_thread(
            &self.thread.repo,
            Path::new(&self.thread.clone_path),
            &self.branch,
            self.twig_token.as_deref(),
        )
    }
}

impl SyncJob {
    /// Pushes this device's outbox to the leader, then pulls other devices' changes.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::NoLeader`] or [`ServiceError::NoApiKey`] if sync is not configured,
    /// or [`ServiceError::Sync`] if the exchange fails.
    pub fn run(&self) -> Result<SyncReport, ServiceError> {
        let _gate = locked(&SYNC_GATE);
        let leader = self.config.leader()?.ok_or(ServiceError::NoLeader)?;
        let api_key = self.config.api_key()?.ok_or(ServiceError::NoApiKey)?;
        let store = DeviceStore::open(&self.config.database_path())?;
        Ok(sync_once(&store, &leader, &api_key)?)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use any_config::Config;
    use any_core::ThreadStatus;
    use any_workspace::remove_clone;

    use super::Service;
    use crate::error::ServiceError;

    type TestResult = Result<(), Box<dyn Error>>;

    struct Fixture {
        root: PathBuf,
        repo: String,
    }

    impl Fixture {
        fn new(name: &str) -> Result<Self, Box<dyn Error>> {
            let root =
                std::env::temp_dir().join(format!("any-service-{name}-{}", std::process::id()));
            remove_clone(&root)?;
            let repo = root.join("repo");
            std::fs::create_dir_all(&repo)?;
            let status = Command::new("sh")
                .arg("-c")
                .arg("git init -q -b main . && git -c user.name=test -c user.email=test@example.invalid commit -q --allow-empty -m init")
                .current_dir(&repo)
                .status()?;
            if !status.success() {
                return Err("could not create the fixture repository".into());
            }
            let repo = repo.to_string_lossy().into_owned();
            Ok(Self { root, repo })
        }

        fn config(&self) -> Result<Config, Box<dyn Error>> {
            let home = self.root.join("home");
            let home = home.to_string_lossy().into_owned();
            Ok(Config::resolve(move |key| {
                (key == "ANY_HOME").then(|| std::ffi::OsString::from(&home))
            })?)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            remove_clone(&self.root).ok();
        }
    }

    #[test]
    fn every_thread_gets_its_own_clone() -> TestResult {
        let fixture = Fixture::new("fresh")?;
        let service = Service::open(&fixture.config()?)?;

        let first = service.create_thread(&fixture.repo, "first")?;
        let second = service.create_thread(&fixture.repo, "second")?;

        assert_eq!(first.status, ThreadStatus::Ready);
        assert_ne!(first.clone_path, second.clone_path);
        assert!(Path::new(&first.clone_path).join(".git").is_dir());
        assert!(Path::new(&second.clone_path).join(".git").is_dir());
        assert_eq!(service.list_threads()?.len(), 2);
        Ok(())
    }

    #[test]
    fn delete_removes_clone_and_hides_thread() -> TestResult {
        let fixture = Fixture::new("delete")?;
        let service = Service::open(&fixture.config()?)?;
        let thread = service.create_thread(&fixture.repo, "doomed")?;

        service.delete_thread(thread.id.as_str())?;

        assert!(!Path::new(&thread.clone_path).exists());
        assert!(service.list_threads()?.is_empty());
        let again = service.delete_thread(thread.id.as_str());
        assert!(matches!(again, Err(ServiceError::NotFound(_))));
        Ok(())
    }

    #[test]
    fn failed_clone_is_saved_and_reported() -> TestResult {
        let fixture = Fixture::new("failed")?;
        let service = Service::open(&fixture.config()?)?;
        let missing = fixture
            .root
            .join("no-such-repo")
            .to_string_lossy()
            .into_owned();

        let result = service.create_thread(&missing, "broken");
        let Err(ServiceError::CloneFailed { id, .. }) = result else {
            return Err("expected a clone failure".into());
        };
        let listed = service.list_threads()?;
        let saved = listed.first().ok_or("failed thread was not saved")?;
        assert_eq!(saved.id, id);
        assert_eq!(saved.status, ThreadStatus::Failed);
        Ok(())
    }

    #[test]
    fn a_thread_is_visible_as_cloning_before_its_clone_finishes() -> TestResult {
        let fixture = Fixture::new("cloning")?;
        let service = Service::open(&fixture.config()?)?;

        let pending = service.start_thread(&fixture.repo, "slow")?;
        let listed = service.list_threads()?;
        assert_eq!(
            listed.first().map(|t| t.status),
            Some(ThreadStatus::Cloning)
        );
        assert!(matches!(
            service.delete_thread(pending.id().as_str()),
            Err(ServiceError::Busy(_))
        ));

        let outcome = pending.clone_repo();
        let finished = service.finish_thread(pending, outcome)?;
        assert_eq!(finished.status, ThreadStatus::Ready);
        Ok(())
    }

    #[test]
    fn failed_thread_can_be_retried() -> TestResult {
        let fixture = Fixture::new("retry")?;
        let service = Service::open(&fixture.config()?)?;
        let later = fixture.root.join("later");
        let later_text = later.to_string_lossy().into_owned();

        let Err(ServiceError::CloneFailed { id, .. }) =
            service.create_thread(&later_text, "retry me")
        else {
            return Err("expected a clone failure".into());
        };

        std::fs::create_dir_all(&later)?;
        let status = Command::new("sh")
            .arg("-c")
            .arg("git init -q -b main . && git -c user.name=test -c user.email=test@example.invalid commit -q --allow-empty -m init")
            .current_dir(&later)
            .status()?;
        if !status.success() {
            return Err("could not create the repository for the retry".into());
        }

        let retried = service.retry_thread(id.as_str())?;
        assert_eq!(retried.status, ThreadStatus::Ready);
        assert!(
            matches!(
                service.retry_thread(id.as_str()),
                Err(ServiceError::NotFailed(_))
            ),
            "a ready thread cannot be retried"
        );
        Ok(())
    }
}
