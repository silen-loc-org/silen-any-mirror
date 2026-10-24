use std::fs;
use std::path::PathBuf;

use any_config::Config;
use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};
use any_store::DeviceStore;
use any_workspace::{clone_thread, remove_clone};

use crate::error::ServiceError;
use crate::sync::{SyncReport, sync_once};

/// Thread operations for one device. Owns the device store.
pub struct Service {
    store: DeviceStore,
    device: DeviceId,
    clones_dir: PathBuf,
    twig_token: Option<String>,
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

    /// Creates a thread: saves it, then gives it a fresh clone of `repo`.
    ///
    /// If the clone fails, the thread is still saved with status `failed`, and the error is returned.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::CloneFailed`] if the clone fails, or a storage or I/O error.
    pub fn create_thread(&self, repo: &str, title: &str) -> Result<Thread, ServiceError> {
        let id = ThreadId::generate()?;
        fs::create_dir_all(&self.clones_dir)?;
        let clone_path = self.clones_dir.join(id.as_str());
        let branch = format!("any/{id}");

        let outcome = clone_thread(repo, &clone_path, &branch, self.twig_token.as_deref());
        let status = if outcome.is_ok() {
            ThreadStatus::Ready
        } else {
            remove_clone(&clone_path)?;
            ThreadStatus::Failed
        };
        let thread = Thread {
            id: id.clone(),
            repo: repo.to_owned(),
            title: title.to_owned(),
            clone_path: clone_path.to_string_lossy().into_owned(),
            status,
            owner: self.device.clone(),
            deleted: false,
        };
        self.store.create_thread(&thread)?;

        match outcome {
            Ok(()) => Ok(thread),
            Err(source) => Err(ServiceError::CloneFailed { id, source }),
        }
    }

    /// Lists threads that are not deleted, newest first.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be read.
    pub fn list_threads(&self) -> Result<Vec<Thread>, ServiceError> {
        Ok(self.store.list_threads()?)
    }

    /// Syncs with the configured leader once: push the outbox, then pull changes.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::NoLeader`] or [`ServiceError::NoApiKey`] if sync is not configured,
    /// or [`ServiceError::Sync`] if the exchange fails.
    pub fn sync(&self) -> Result<SyncReport, ServiceError> {
        let leader = self.config.leader()?.ok_or(ServiceError::NoLeader)?;
        let api_key = self.config.api_key().ok_or(ServiceError::NoApiKey)?;
        Ok(sync_once(&self.store, &leader, api_key)?)
    }

    /// Deletes a thread owned by this device: removes its clone and records the tombstone.
    ///
    /// # Errors
    ///
    /// Returns [`ServiceError::NotFound`] for unknown or deleted threads,
    /// [`ServiceError::NotOwner`] for threads owned elsewhere, or a storage or I/O error.
    pub fn delete_thread(&self, id: &str) -> Result<Thread, ServiceError> {
        let id = ThreadId::parse(id)?;
        let thread = match self.store.get_thread(&id)? {
            Some(thread) if !thread.deleted => thread,
            _ => return Err(ServiceError::NotFound(id)),
        };
        if thread.owner != self.device {
            return Err(ServiceError::NotOwner(id));
        }
        remove_clone(&PathBuf::from(&thread.clone_path))?;
        self.store.mark_deleted(&thread)?;
        Ok(thread)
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
}
