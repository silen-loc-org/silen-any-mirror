//! Two devices and one leader, over real TCP. Covers push, pull, ownership, tombstones, and wrong keys.
use std::error::Error;
use std::ffi::OsString;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use any_config::{Config, write_device_key};
use any_core::{generate_key, sha256_hex};
use any_service::{Service, ServiceError, serve_leader_on};
use any_store::LeaderStore;
use any_workspace::remove_clone;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    root: PathBuf,
    repo: String,
    leader: String,
    registrar: LeaderStore,
}

impl Fixture {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = std::env::temp_dir().join(format!("any-sync-{name}-{}", std::process::id()));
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

        let database = root.join("leader.db");
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let leader = format!("http://{}", listener.local_addr()?);
        let server_store = LeaderStore::open(Path::new(&database))?;
        let registrar = LeaderStore::open(Path::new(&database))?;
        thread::spawn(move || serve_leader_on(&listener, server_store));

        Ok(Self {
            repo: repo.to_string_lossy().into_owned(),
            leader,
            registrar,
            root,
        })
    }

    /// A device with its own home. With `registered`, the leader knows its key; otherwise
    /// the device holds a key the leader has never seen.
    fn device(&self, name: &str, registered: bool) -> Result<Service, Box<dyn Error>> {
        let home = self.root.join(name);
        let home_text = home.to_string_lossy().into_owned();
        let leader = self.leader.clone();
        let config = Config::resolve(move |var| {
            let value = match var {
                "ANY_HOME" => Some(home_text.clone()),
                "ANY_LEADER" => Some(leader.clone()),
                _ => None,
            };
            value.map(OsString::from)
        })?;
        let service = Service::open(&config)?;
        let key = generate_key()?;
        write_device_key(&home, &key)?;
        if registered {
            self.registrar
                .add_device(service.device(), name, &sha256_hex(key.as_bytes()))?;
        }
        Ok(service)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        remove_clone(&self.root).ok();
    }
}

#[test]
fn thread_created_on_one_device_appears_on_the_other() -> TestResult {
    let fixture = Fixture::new("visible")?;
    let laptop = fixture.device("laptop", true)?;
    let desktop = fixture.device("desktop", true)?;

    let thread = laptop.create_thread(&fixture.repo, "from laptop")?;
    let pushed = laptop.sync()?;
    assert_eq!(
        pushed.pushed, 2,
        "creating a thread queues `cloning` and `ready`"
    );

    let pulled = desktop.sync()?;
    assert_eq!(pulled.pulled, 2);
    let seen = desktop.list_threads()?;
    assert_eq!(seen.len(), 1);
    assert_eq!(seen.first().map(|t| t.id.clone()), Some(thread.id));
    Ok(())
}

#[test]
fn sync_is_idempotent_and_own_threads_are_not_duplicated() -> TestResult {
    let fixture = Fixture::new("idempotent")?;
    let laptop = fixture.device("laptop", true)?;
    laptop.create_thread(&fixture.repo, "one")?;
    laptop.sync()?;

    let again = laptop.sync()?;
    assert_eq!(again.pushed, 0);
    assert_eq!(again.pulled, 0);
    assert_eq!(laptop.list_threads()?.len(), 1);
    Ok(())
}

#[test]
fn only_the_owner_can_change_a_thread() -> TestResult {
    let fixture = Fixture::new("owner")?;
    let laptop = fixture.device("laptop", true)?;
    let desktop = fixture.device("desktop", true)?;
    let thread = laptop.create_thread(&fixture.repo, "mine")?;
    laptop.sync()?;
    desktop.sync()?;

    let attempt = desktop.delete_thread(thread.id.as_str());
    assert!(matches!(attempt, Err(ServiceError::NotOwner(_))));
    Ok(())
}

#[test]
fn deletion_on_the_owner_hides_the_thread_everywhere() -> TestResult {
    let fixture = Fixture::new("tombstone")?;
    let laptop = fixture.device("laptop", true)?;
    let desktop = fixture.device("desktop", true)?;
    let thread = laptop.create_thread(&fixture.repo, "short lived")?;
    laptop.sync()?;
    desktop.sync()?;
    assert_eq!(desktop.list_threads()?.len(), 1);

    laptop.delete_thread(thread.id.as_str())?;
    laptop.sync()?;
    desktop.sync()?;
    assert!(desktop.list_threads()?.is_empty());
    assert!(laptop.list_threads()?.is_empty());
    Ok(())
}

#[test]
fn unregistered_key_is_refused_and_changes_nothing() -> TestResult {
    let fixture = Fixture::new("wrongkey")?;
    let laptop = fixture.device("laptop", true)?;
    laptop.create_thread(&fixture.repo, "queued")?;

    let intruder = fixture.device("intruder", false)?;
    let result = intruder.sync();
    assert!(
        matches!(result, Err(ServiceError::Sync(_))),
        "got {result:?}"
    );
    assert!(intruder.list_threads()?.is_empty());

    laptop.sync()?;
    Ok(())
}

#[test]
fn revoked_device_is_refused() -> TestResult {
    let fixture = Fixture::new("revoked")?;
    let laptop = fixture.device("laptop", true)?;
    laptop.create_thread(&fixture.repo, "before revoke")?;
    laptop.sync()?;

    assert!(fixture.registrar.remove_device(laptop.device())?);
    laptop.create_thread(&fixture.repo, "after revoke")?;
    assert!(matches!(laptop.sync(), Err(ServiceError::Sync(_))));
    Ok(())
}

#[test]
fn sync_without_a_leader_says_so() -> TestResult {
    let fixture = Fixture::new("noleader")?;
    let home = fixture.root.join("alone").to_string_lossy().into_owned();
    let config = Config::resolve(move |var| (var == "ANY_HOME").then(|| OsString::from(&home)))?;
    let alone = Service::open(&config)?;
    assert!(matches!(alone.sync(), Err(ServiceError::NoLeader)));
    Ok(())
}
