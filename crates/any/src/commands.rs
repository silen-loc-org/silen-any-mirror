use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::Duration;

use any_client::LocalClient;
use any_config::{Config, write_device_key, write_leader};
use any_core::{DeviceId, Thread, ThreadId, default_title, generate_key, is_key, sha256_hex};
use any_service::{Service, acquire_lock, serve_leader, serve_local, spawn_sync_loop};
use any_store::{DeviceStore, LeaderStore};
use any_tls::https;

use crate::cli::{Command, parse};
use crate::tui;

const HELP: &str = "any: one command to run coding threads on every device

usage:
  any                                   open the TUI (starts the service if needed)
  any thread new --repo <repo> [--title <title>]
  any thread list
  any thread delete <id>
  any thread retry <id>                 clone a failed thread again
  any service                           run the local service in the foreground
  any auth <leader-url> --device <id> --key <key>
                                        save the leader and this device's key
  any sync                              sync with the leader now
  any stop                              stop the local service
  any leader                            run the leader (on the VPS)
  any leader install                    install and start the leader as a systemd unit (sudo)
  any leader device add <name>          register a device and print its key once
  any leader device list                list registered devices
  any leader device remove <id>         revoke a device's key
  any --version
";

const START_POLLS: u32 = 100;
/// A sync in progress can take up to its I/O timeouts, so a stop waits longer than a start.
const STOP_POLLS: u32 = 600;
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
        Command::LeaderInstall => install_leader(&Config::load()?, out)?,
        Command::LeaderDeviceAdd { name } => {
            let store = open_leader_store(&Config::load()?)?;
            let name = name.trim();
            if name.is_empty() {
                return Err("the device name cannot be empty".into());
            }
            let id = DeviceId::generate()?;
            let key = generate_key()?;
            store.add_device(&id, name, &sha256_hex(key.as_bytes()))?;
            writeln!(out, "added device {name} ({id})")?;
            writeln!(out, "on that device, run (the key is shown only once):")?;
            writeln!(out, "  any auth <leader-url> --device {id} --key {key}")?;
        }
        Command::LeaderDeviceList => {
            let store = open_leader_store(&Config::load()?)?;
            for device in store.devices()? {
                writeln!(out, "{}  {}", device.id, device.name)?;
            }
        }
        Command::LeaderDeviceRemove { id } => {
            let store = open_leader_store(&Config::load()?)?;
            if store.remove_device(&DeviceId::parse(&id)?)? {
                writeln!(out, "removed device {id}; its key no longer works")?;
            } else {
                return Err(format!("no device with id {id}").into());
            }
        }
        Command::Auth {
            leader,
            device,
            key,
        } => {
            let config = Config::load()?;
            if !leader.starts_with("http://") {
                return Err(
                    "the leader URL must start with http:// (TLS is not supported yet)".into(),
                );
            }
            if !is_key(&key) {
                return Err("the key must be 64 lowercase hex characters".into());
            }
            let device = DeviceId::parse(&device)?;
            if LocalClient::new(config.socket_path()).is_running() {
                stop_service(&config, out)?;
            }
            fs::create_dir_all(config.home())?;
            DeviceStore::open(&config.database_path())?.adopt_device_id(&device)?;
            write_device_key(config.home(), &key)?;
            write_leader(config.home(), &leader)?;
            writeln!(out, "this device is {device}; leader set to {leader}")?;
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
        Command::ThreadRetry { id } => {
            let client = ensure_service(&Config::load()?)?;
            let thread = client.retry_thread(&id)?;
            writeln!(out, "retried {}", describe(&thread))?;
        }
        Command::ThreadAsk { id, prompt } => {
            ask_thread(&Config::load()?, &id, &prompt, out)?;
        }
    }
    Ok(())
}

fn ask_thread(
    config: &Config,
    id: &str,
    prompt: &str,
    out: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let key = config
        .opencode_api_key()
        .ok_or("OPENCODE_API_KEY is not set")?
        .to_owned();
    let thread_id = ThreadId::parse(id).ok();
    let store = DeviceStore::open(&config.database_path()).ok();
    if let (Some(tid), Some(s)) = (thread_id.as_ref(), store.as_ref()) {
        drop(s.append_message(tid, "user", prompt));
    }
    let escaped = escape(prompt);
    let mut body = String::from(
        "{\"model\":\"claude-haiku-5-5\",\"max_tokens\":1024,\"messages\":[{\"role\":\"user\",\"content\":\"",
    );
    body.push_str(&escaped);
    body.push_str("\"}]}");
    let auth = format!("Bearer {key}");
    let header_refs = vec![
        ("Authorization", auth.as_str()),
        ("x-opencode-session", "any-thread"),
        ("User-Agent", "any/0.1.0"),
        ("Content-Type", "application/json"),
    ];
    let reply = https::post(
        "opencode.ai",
        "/inference/go/anthropic/v1/messages",
        &body,
        &header_refs,
    )?;
    let text = extract_text(&reply).unwrap_or_else(|| reply.clone());
    if let (Some(tid), Some(s)) = (thread_id.as_ref(), store.as_ref()) {
        drop(s.append_message(tid, "assistant", &text));
    }
    writeln!(out, "{text}")?;
    Ok(())
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push('"'),
            _ => out.push(c),
        }
    }
    out
}

fn extract_text(json: &str) -> Option<String> {
    let marker = "\"text\":\"";
    let start = json.find(marker)? + marker.len();
    let rest = &json[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            break;
        }
        if c == '\\' {
            if let Some(next) = chars.next() {
                match next {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => out.push(other),
                }
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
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
    any_tty::install_terminate_handler()?;
    let service = Service::open(config)?;
    spawn_sync_loop(config.clone(), SYNC_INTERVAL);
    serve_local(&config.socket_path(), service)?;
    fs::remove_file(config.pid_path()).ok();
    fs::remove_file(config.socket_path()).ok();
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
    for _ in 0..STOP_POLLS {
        if !client.is_running() {
            fs::remove_file(&pid_path).ok();
            writeln!(out, "stopped any service (pid {pid})")?;
            return Ok(());
        }
        thread::sleep(START_POLL_INTERVAL);
    }
    Err(format!("the service (pid {pid}) did not stop").into())
}

/// Opens the leader database under `$ANY_HOME`, creating the directory first.
fn open_leader_store(config: &Config) -> Result<LeaderStore, Box<dyn Error>> {
    fs::create_dir_all(config.home())?;
    Ok(LeaderStore::open(&config.leader_database_path())?)
}

const UNIT_PATH: &str = "/etc/systemd/system/any-leader.service";

/// Writes the leader's systemd unit and starts it. Needs root.
fn install_leader(config: &Config, out: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    let user = std::env::var("SUDO_USER")
        .or_else(|_| std::env::var("USER"))
        .ok()
        .filter(|user| user != "root");
    let unit = leader_unit(
        &exe.to_string_lossy(),
        &config.home().to_string_lossy(),
        config.listen(),
        user.as_deref(),
    );
    fs::write(UNIT_PATH, unit).map_err(|err| {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            format!("writing {UNIT_PATH} needs root; run `sudo any leader install`")
        } else {
            format!("cannot write {UNIT_PATH}: {err}")
        }
    })?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "any-leader"])?;
    writeln!(out, "installed {UNIT_PATH} and started any-leader")?;
    writeln!(out, "logs: journalctl -u any-leader")?;
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<(), Box<dyn Error>> {
    let status = Process::new("systemctl").args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("systemctl {} failed", args.join(" ")).into())
    }
}

/// The unit file for the leader. The leader runs `any leader` with the same home and listen address
/// this command was started with, as `user` when one is given.
fn leader_unit(exe: &str, home: &str, listen: &str, user: Option<&str>) -> String {
    let user_line = user.map_or_else(String::new, |user| format!("User={user}\n"));
    format!(
        "[Unit]\n\
         Description=any leader: syncs threads between devices\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         ExecStart=\"{exe}\" leader\n\
         Environment=ANY_HOME={home}\n\
         Environment=ANY_LISTEN={listen}\n\
         {user_line}\
         Restart=on-failure\n\
         RestartSec=2\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

fn run_leader(config: &Config) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(config.home())?;
    let _lock = acquire_lock(&config.leader_lock_path())?;
    let store = LeaderStore::open(&config.leader_database_path())?;
    serve_leader(config.listen(), store)?;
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

#[cfg(test)]
mod tests {
    use super::leader_unit;

    #[test]
    fn unit_runs_the_leader_with_its_home_and_address() {
        let unit = leader_unit("/usr/bin/any", "/var/lib/any", "0.0.0.0:7447", Some("ops"));
        assert!(unit.contains("ExecStart=\"/usr/bin/any\" leader\n"));
        assert!(unit.contains("Environment=ANY_HOME=/var/lib/any\n"));
        assert!(unit.contains("Environment=ANY_LISTEN=0.0.0.0:7447\n"));
        assert!(unit.contains("User=ops\n"));
        assert!(unit.contains("Restart=on-failure\n"));
    }

    #[test]
    fn unit_without_a_user_runs_as_root() {
        assert!(!leader_unit("/usr/bin/any", "/h", "x:1", None).contains("User="));
    }
}
