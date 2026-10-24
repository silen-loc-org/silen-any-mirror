//! Two devices and one leader, over real TCP. Covers push, pull, ownership, tombstones, and wrong keys.
use std::error::Error;
use std::ffi::OsString;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use any_config::Config;
use any_service::{Service, ServiceError, serve_leader_on};
use any_store::LeaderStore;
use any_workspace::remove_clone;

type TestResult = Result<(), Box<dyn Error>>;

const KEY: &str = "leader-secret";

struct Fixture {
    root: PathBuf,
    repo: String,
    leader: String,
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

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let leader = format!("http://{}", listener.local_addr()?);
        let store = LeaderStore::open(Path::new(":memory:"))?;
        thread::spawn(move || serve_leader_on(&listener, store, KEY.to_owned()));

        Ok(Self {
            repo: repo.to_string_lossy().into_owned(),
            leader,
            root,
        })
    }

    fn device(&self, name: &str, key: Option<&str>) -> Result<Service, Box<dyn Error>> {
        let home = self.root.join(name).to_string_lossy().into_owned();
        let leader = self.leader.clone();
        let key = key.map(str::to_owned);
        let config = Config::resolve(move |var| {
            let value = match var {
                "ANY_HOME" => Some(home.clone()),
                "ANY_LEADER" => Some(leader.clone()),
                "API_KEY" => key.clone(),
                _ => None,
            };
            value.map(OsString::from)
        })?;
        Ok(Service::open(&config)?)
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
    let laptop = fixture.device("laptop", Some(KEY))?;
    let desktop = fixture.device("desktop", Some(KEY))?;

    let thread = laptop.create_thread(&fixture.repo, "from laptop")?;
    let pushed = laptop.sync()?;
    assert_eq!(pushed.pushed, 1);

    let pulled = desktop.sync()?;
    assert_eq!(pulled.pulled, 1);
    let seen = desktop.list_threads()?;
    assert_eq!(seen.len(), 1);
    assert_eq!(seen.first().map(|t| t.id.clone()), Some(thread.id));
    Ok(())
}

#[test]
fn sync_is_idempotent_and_own_threads_are_not_duplicated() -> TestResult {
    let fixture = Fixture::new("idempotent")?;
    let laptop = fixture.device("laptop", Some(KEY))?;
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
    let laptop = fixture.device("laptop", Some(KEY))?;
    let desktop = fixture.device("desktop", Some(KEY))?;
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
    let laptop = fixture.device("laptop", Some(KEY))?;
    let desktop = fixture.device("desktop", Some(KEY))?;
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
fn wrong_key_is_refused_and_changes_nothing() -> TestResult {
    let fixture = Fixture::new("wrongkey")?;
    let laptop = fixture.device("laptop", Some(KEY))?;
    laptop.create_thread(&fixture.repo, "queued")?;

    let intruder = fixture.device("intruder", Some("guess"))?;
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
fn sync_without_a_leader_says_so() -> TestResult {
    let fixture = Fixture::new("noleader")?;
    let home = fixture.root.join("alone").to_string_lossy().into_owned();
    let config = Config::resolve(move |var| (var == "ANY_HOME").then(|| OsString::from(&home)))?;
    let alone = Service::open(&config)?;
    assert!(matches!(alone.sync(), Err(ServiceError::NoLeader)));
    Ok(())
}
