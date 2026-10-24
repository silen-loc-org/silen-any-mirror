//! The interactive screen: raw terminal, alternate screen, and the event loop.
//!
//! Keys arrive on a reader thread. The loop also wakes every [`REFRESH_EVERY`]
//! so changes from other devices show up without a key press.
use std::error::Error;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use std::time::{SystemTime, UNIX_EPOCH};

use any_client::LocalClient;
use any_core::default_title;
use any_protocol::status::Status;
use any_tty::{RawMode, window_size};
use any_tui::{Action, App, handle_key, parse_keys_buffered, render};

const ENTER_SCREEN: &str = "\x1b[?1049h\x1b[?25l";
const LEAVE_SCREEN: &str = "\x1b[?25h\x1b[?1049l";
const CLEAR: &str = "\x1b[H\x1b[2J";
const FALLBACK_SIZE: (u16, u16) = (80, 24);
const REFRESH_EVERY: Duration = Duration::from_secs(2);
/// A device with no request to the leader for this long is shown as offline.
const OFFLINE_AFTER_SECS: i64 = 120;
const KEY_BUFFER: usize = 32;

/// Runs the TUI until the user quits. The terminal is restored on every exit path.
///
/// # Errors
///
/// Returns an error if the terminal is not interactive, the service cannot be
/// reached, or writing to the terminal fails.
pub fn run(client: &LocalClient) -> Result<(), Box<dyn Error>> {
    let stdin_fd = io::stdin().as_raw_fd();
    let _raw = RawMode::enable(stdin_fd)?;
    let mut out = io::stdout().lock();
    write!(out, "{ENTER_SCREEN}")?;
    let result = event_loop(client, &mut out);
    write!(out, "{LEAVE_SCREEN}").ok();
    out.flush().ok();
    result
}

fn event_loop(client: &LocalClient, out: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let mut app = App::new(client.list_threads()?);
    reload_status(client, &mut app);
    let keys = spawn_key_reader();
    let mut pending = Vec::new();
    loop {
        let (width, height) = window_size(io::stdout().as_raw_fd()).unwrap_or(FALLBACK_SIZE);
        write!(out, "{CLEAR}{}", render(&app, width, height))?;
        out.flush()?;

        let actions: Vec<Action> = match keys.recv_timeout(REFRESH_EVERY) {
            Ok(bytes) => parse_keys_buffered(&mut pending, &bytes)
                .into_iter()
                .map(|key| handle_key(&mut app, key))
                .collect(),
            Err(RecvTimeoutError::Timeout) => vec![Action::Refresh],
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        for action in actions {
            if !perform(client, &mut app, action) {
                return Ok(());
            }
        }
    }
}

/// Carries out one action. Returns `false` when the UI should close.
fn perform(client: &LocalClient, app: &mut App, action: Action) -> bool {
    match action {
        Action::None => {}
        Action::Quit => return false,
        Action::Refresh => reload(client, app),
        Action::Retry { id } => {
            match client.retry_thread(&id) {
                Ok(thread) => app.set_status(format!("retried {}", thread.title)),
                Err(err) => app.set_status(err.to_string()),
            }
            reload(client, app);
        }
        Action::Create { repo } => {
            let title = default_title(&repo);
            match client.create_thread(&repo, &title) {
                Ok(thread) => app.set_status(format!("created {}", thread.title)),
                Err(err) => app.set_status(err.to_string()),
            }
            reload(client, app);
        }
        Action::Delete { id } => {
            match client.delete_thread(&id) {
                Ok(thread) => app.set_status(format!("deleted {}", thread.title)),
                Err(err) => app.set_status(err.to_string()),
            }
            reload(client, app);
        }
        Action::Sync => {
            match client.sync() {
                Ok(summary) => app.set_status(summary),
                Err(err) => app.set_status(err.to_string()),
            }
            reload(client, app);
        }
    }
    true
}

fn reload(client: &LocalClient, app: &mut App) {
    match client.list_threads() {
        Ok(threads) => app.replace_threads(threads),
        Err(err) => app.set_status(err.to_string()),
    }
    reload_status(client, app);
}

fn reload_status(client: &LocalClient, app: &mut App) {
    match client.status() {
        Ok(status) => {
            let now = unix_now();
            app.set_remote(remote_line(&status, now), owner_labels(&status, now));
        }
        Err(err) => app.set_remote(format!("service error: {err}"), Vec::new()),
    }
}

/// Names for the owner field, as `(id, label)`. A device that has not made a request for a while
/// is marked `(offline?)`, which is why a thread it owns cannot be changed from here.
fn owner_labels(status: &Status, now: i64) -> Vec<(String, String)> {
    status
        .devices
        .iter()
        .map(|(id, name, seen)| {
            let offline = status.this_device.as_deref() != Some(id.as_str())
                && now.saturating_sub(*seen) > OFFLINE_AFTER_SECS;
            let label = if offline {
                format!("{name} (offline?)")
            } else {
                name.clone()
            };
            (id.clone(), label)
        })
        .collect()
}

/// One line for the header: whether a leader is set, and how the last sync went.
fn remote_line(status: &Status, now: i64) -> String {
    if status.leader.is_none() {
        return "no leader (run any auth)".to_owned();
    }
    if let Some(error) = &status.last_sync_error {
        return format!("sync failed: {error}");
    }
    status.last_sync_ok.map_or_else(
        || "not synced yet".to_owned(),
        |at| format!("synced {} ago", ago(now.saturating_sub(at))),
    )
}

fn ago(seconds: i64) -> String {
    match seconds {
        ..60 => format!("{}s", seconds.max(0)),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(0))
}

fn spawn_key_reader() -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buffer = [0_u8; KEY_BUFFER];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(read) => {
                    let bytes = buffer.get(..read).unwrap_or_default().to_vec();
                    if sender.send(bytes).is_err() {
                        return;
                    }
                }
            }
        }
    });
    receiver
}
