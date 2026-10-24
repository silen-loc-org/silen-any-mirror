use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::Duration;

use any_client::LocalClient;
use any_config::{Config, write_leader};
use any_core::{Thread, default_title};
use any_service::{Service, acquire_lock, serve_leader, serve_local, spawn_sync_loop};

use crate::cli::{Command, parse};
use crate::tui;
use any_store::LeaderStore;

const HELP: &str = "any: one command to run coding threads on every device

usage:
  any                                   open the TUI (starts the service if needed)
  any thread new --repo <repo> [--title <title>]
  any thread list
  any thread delete <id>
  any service                           run the local service in the foreground
  any auth <leader-url>                 save the leader address (needs API_KEY)
  any sync                              sync with the leader now
  any stop                              stop the local service
  any leader                            run the leader (on the VPS, needs API_KEY)
  any --version
";

const START_POLLS: u32 = 100;
const START_POLL_INTERVAL: Duration = Duration::from_millis(50);
const SYNC_INTERVAL: Duration = Duration::from_secs(5);

/// Parses `args` and runs the command, writing output to `out`.
///
/// # Errors
///
/// Returns an error for usage mistakes, configuration problems, or failed thread operations.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<(), Box<dyn Error>> {
    match parse(args)? {
        Command::Help => write!(out, "{HELP}")?,
        Command::Version => writeln!(out, "any {}", env!("CARGO_PKG_VERSION"))?,
        Command::Tui => {
            let client = ensure_service(&Config::load()?)?;
            tui::run(&client)?;
        }
        Command::Service => run_service(&Config::load()?)?,
        Command::Leader => run_leader(&Config::load()?)?,
        Command::Stop => stop_service(&Config::load()?, out)?,
        Command::Auth { leader } => {
            let config = Config::load()?;
            if !leader.starts_with("http://") {
                return Err(
                    "the leader URL must start with http:// (TLS is not supported yet)".into(),
                );
            }
            if config.api_key().is_none() {
                return Err("set API_KEY (the leader key) before running any auth".into());
            }
            write_leader(config.home(), &leader)?;
            writeln!(out, "leader set to {leader}")?;
        }
        Command::Sync => {
            let client = ensure_service(&Config::load()?)?;
            writeln!(out, "{}", client.sync()?)?;
        }
        Command::ThreadNew { repo, title } => {
            let client = ensure_service(&Config::load()?)?;
            let title = title.unwrap_or_else(|| default_title(&repo));
            let thread = client.create_thread(&repo, &title)?;
            writeln!(out, "created {}", describe(&thread))?;
        }
        Command::ThreadList => {
            let client = ensure_service(&Config::load()?)?;
            for thread in client.list_threads()? {
                writeln!(out, "{}", describe(&thread))?;
            }
        }
        Command::ThreadDelete { id } => {
            let client = ensure_service(&Config::load()?)?;
            let thread = client.delete_thread(&id)?;
            writeln!(out, "deleted {}", thread.id)?;
        }
    }
    Ok(())
}

/// Returns a client for a running service, starting one in the background if needed.
fn ensure_service(config: &Config) -> Result<LocalClient, Box<dyn Error>> {
    let client = LocalClient::new(config.socket_path());
    if client.is_running() {
        return Ok(client);
    }
    fs::create_dir_all(config.home())?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(config.home().join("service.log"))?;
    let log_errors = log.try_clone()?;
    Process::new(std::env::current_exe()?)
        .arg("service")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_errors))
        .process_group(0)
        .spawn()?;
    for _ in 0..START_POLLS {
        if client.is_running() {
            return Ok(client);
        }
        thread::sleep(START_POLL_INTERVAL);
    }
    Err(format!(
        "the any service did not start; see {}",
        config.home().join("service.log").display()
    )
    .into())
}

fn run_service(config: &Config) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(config.home())?;
    let _lock = acquire_lock(&config.lock_path())?;
    fs::write(config.pid_path(), std::process::id().to_string())?;
    let service = Service::open(config)?;
    spawn_sync_loop(config.clone(), SYNC_INTERVAL);
    serve_local(&config.socket_path(), service)?;
    Ok(())
}

fn stop_service(config: &Config, out: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let pid_path = config.pid_path();
    let client = LocalClient::new(config.socket_path());
    let Ok(pid) = fs::read_to_string(&pid_path) else {
        writeln!(out, "any service is not running")?;
        return Ok(());
    };
    let pid = pid.trim().to_owned();
    if !client.is_running() {
        fs::remove_file(&pid_path).ok();
        writeln!(out, "any service is not running")?;
        return Ok(());
    }
    let status = Process::new("kill").arg(&pid).status()?;
    if !status.success() {
        return Err(format!("could not signal the service (pid {pid})").into());
    }
    for _ in 0..START_POLLS {
        if !client.is_running() {
            fs::remove_file(&pid_path).ok();
            writeln!(out, "stopped any service (pid {pid})")?;
            return Ok(());
        }
        thread::sleep(START_POLL_INTERVAL);
    }
    Err(format!("the service (pid {pid}) did not stop").into())
}

fn run_leader(config: &Config) -> Result<(), Box<dyn Error>> {
    let api_key = config
        .api_key()
        .ok_or("set API_KEY before running the leader")?
        .to_owned();
    fs::create_dir_all(config.home())?;
    let _lock = acquire_lock(&config.leader_lock_path())?;
    let store = LeaderStore::open(&config.leader_database_path())?;
    serve_leader(config.listen(), store, api_key)?;
    Ok(())
}

fn describe(thread: &Thread) -> String {
    format!(
        "{}  {}  {}  ({})",
        thread.id,
        thread.status.as_str(),
        thread.title,
        thread.repo
    )
}
