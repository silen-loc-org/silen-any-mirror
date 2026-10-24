//! Device side of sync. Push the outbox to the leader, then pull the leader's change log.
use std::fmt;
use std::io::{self, Write};
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use any_config::{Config, ConfigError};
use any_core::DeviceId;
use any_protocol::sync::{parse_ack, parse_sequenced_line, sequenced_line};
use any_protocol::{Method, ProtocolError, Request, Response, round_trip};
use any_store::{DeviceStore, StoreError};

use crate::leader::parse_devices;
use crate::{LAST_SYNC_ERROR, LAST_SYNC_OK, SYNC_GATE, locked};

const PAGE: i64 = 500;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_PORT: u16 = 7447;
const HTTP_PREFIX: &str = "http://";

/// How many local changes a device sent and applied in one sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncReport {
    /// Changes accepted by the leader and removed from the outbox.
    pub pushed: usize,
    /// Changes from other devices applied to the local store.
    pub pulled: usize,
}

/// Errors from a sync run.
#[derive(Debug)]
pub enum SyncError {
    /// The leader URL is not usable.
    BadLeader(String),
    /// The leader cannot be reached.
    Connect(io::Error),
    /// The exchange failed or the answer was malformed.
    Protocol(ProtocolError),
    /// The local store failed.
    Store(StoreError),
    /// The configuration could not be read.
    Config(ConfigError),
    /// The leader refused the request, for example with a wrong key.
    Refused {
        /// HTTP status code.
        status: u16,
        /// The leader's message.
        message: String,
    },
    /// The leader accepted fewer changes than were sent, so the outbox cannot advance.
    Stalled,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadLeader(reason) => f.write_str(reason),
            Self::Connect(err) => write!(f, "cannot reach the leader: {err}"),
            Self::Protocol(err) => write!(f, "leader exchange failed: {err}"),
            Self::Store(err) => write!(f, "{err}"),
            Self::Config(err) => write!(f, "{err}"),
            Self::Refused { status, message } => {
                write!(f, "leader refused the request ({status}): {message}")
            }
            Self::Stalled => f.write_str("leader accepted fewer changes than were sent"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<StoreError> for SyncError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<ConfigError> for SyncError {
    fn from(err: ConfigError) -> Self {
        Self::Config(err)
    }
}

/// Pushes this device's outbox to `leader`, then pulls and applies other devices' changes.
///
/// # Errors
///
/// Returns an error if the leader is unreachable, refuses the key, or answers
/// with something unexpected. Local state is only changed for changes that were
/// accepted or applied.
pub fn sync_once(
    store: &DeviceStore,
    leader: &str,
    api_key: &str,
) -> Result<SyncReport, SyncError> {
    let result = sync_steps(store, leader, api_key);
    match &result {
        Ok(_) => {
            store.set_state(LAST_SYNC_OK, &unix_now().to_string()).ok();
            store.set_state(LAST_SYNC_ERROR, "").ok();
        }
        Err(err) => {
            store.set_state(LAST_SYNC_ERROR, &err.to_string()).ok();
        }
    }
    result
}

fn sync_steps(store: &DeviceStore, leader: &str, api_key: &str) -> Result<SyncReport, SyncError> {
    let address = leader_address(leader)?;
    let device = store.device_id()?;
    let pushed = push_outbox(store, &address, &device, api_key)?;
    let pulled = pull_changes(store, &address, &device, api_key)?;
    refresh_names(store, &address, &device, api_key)?;
    Ok(SyncReport { pushed, pulled })
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(0))
}

/// Syncs every `interval` on a background thread, using its own database connection.
/// Leader and key are re-read on every tick, so `any auth` takes effect without a restart.
pub fn spawn_sync_loop(config: Config, interval: Duration) {
    thread::spawn(move || {
        loop {
            if let Err(err) = sync_tick(&config) {
                log(&format!("sync failed: {err}"));
            }
            thread::sleep(interval);
        }
    });
}

fn sync_tick(config: &Config) -> Result<(), SyncError> {
    let _gate = locked(&SYNC_GATE);
    let (Some(leader), Some(api_key)) = (config.leader()?, config.api_key()?) else {
        return Ok(());
    };
    let store = DeviceStore::open(&config.database_path())?;
    sync_once(&store, &leader, &api_key).map(|_| ())
}

fn log(message: &str) {
    writeln!(io::stderr().lock(), "any: {message}").ok();
}

fn push_outbox(
    store: &DeviceStore,
    address: &str,
    device: &DeviceId,
    api_key: &str,
) -> Result<usize, SyncError> {
    let mut total = 0;
    loop {
        let rows = store.outbox_after(0, PAGE)?;
        let Some(last) = rows.last() else {
            return Ok(total);
        };
        let body: Vec<String> = rows
            .iter()
            .map(|row| sequenced_line(row.seq, &row.thread))
            .collect();
        let request = Request::new(Method::Post, "/v1/push", body.join("\n").into_bytes());
        let response = call(address, api_key, device, &request)?;
        let (acked, _rejected) =
            parse_ack(response.text().trim_end()).map_err(SyncError::Protocol)?;
        if acked < last.seq {
            return Err(SyncError::Stalled);
        }
        store.ack_outbox(acked)?;
        total += rows.len();
    }
}

fn pull_changes(
    store: &DeviceStore,
    address: &str,
    device: &DeviceId,
    api_key: &str,
) -> Result<usize, SyncError> {
    let mut cursor = store.pull_cursor()?;
    let mut applied = 0;
    loop {
        let path = format!("/v1/changes?after={cursor}&limit={PAGE}");
        let response = call(
            address,
            api_key,
            device,
            &Request::new(Method::Get, path, Vec::new()),
        )?;
        let text = response.text();
        let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
        for line in &lines {
            let (seq, thread) = parse_sequenced_line(line).map_err(SyncError::Protocol)?;
            if store.apply_remote(&thread)? {
                applied += 1;
            }
            cursor = seq;
        }
        store.set_pull_cursor(cursor)?;
        if lines.len() < usize::try_from(PAGE).unwrap_or(usize::MAX) {
            return Ok(applied);
        }
    }
}

fn refresh_names(
    store: &DeviceStore,
    address: &str,
    device: &DeviceId,
    api_key: &str,
) -> Result<(), SyncError> {
    let response = call(
        address,
        api_key,
        device,
        &Request::new(Method::Get, "/v1/devices", Vec::new()),
    )?;
    let devices = parse_devices(&response.text()).map_err(SyncError::Protocol)?;
    store.replace_devices(&devices)?;
    Ok(())
}

fn call(
    address: &str,
    api_key: &str,
    device: &DeviceId,
    request: &Request,
) -> Result<Response, SyncError> {
    let mut stream = TcpStream::connect(address).map_err(SyncError::Connect)?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(SyncError::Connect)?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(SyncError::Connect)?;
    let authorized = request
        .clone()
        .with_header("authorization", format!("Bearer {api_key}"))
        .with_header("x-device-id", device.as_str());
    let response = round_trip(&mut stream, &authorized).map_err(SyncError::Protocol)?;
    if (200..300).contains(&response.status) {
        Ok(response)
    } else {
        Err(SyncError::Refused {
            status: response.status,
            message: response.text(),
        })
    }
}

/// Turns `http://host[:port]` into `host:port`. TLS is not supported yet.
fn leader_address(leader: &str) -> Result<String, SyncError> {
    let rest = leader.strip_prefix(HTTP_PREFIX).ok_or_else(|| {
        SyncError::BadLeader(
            "the leader URL must start with http:// (TLS is not supported yet)".to_owned(),
        )
    })?;
    let host = rest.trim_end_matches('/');
    if host.is_empty() {
        return Err(SyncError::BadLeader(
            "the leader URL has no host".to_owned(),
        ));
    }
    if host.contains(':') {
        Ok(host.to_owned())
    } else {
        Ok(format!("{host}:{DEFAULT_PORT}"))
    }
}

#[cfg(test)]
mod tests {
    use super::leader_address;

    #[test]
    fn leader_address_adds_default_port_and_rejects_https() {
        assert_eq!(
            leader_address("http://vps.example").ok().as_deref(),
            Some("vps.example:7447")
        );
        assert_eq!(
            leader_address("http://10.0.0.2:9000/").ok().as_deref(),
            Some("10.0.0.2:9000")
        );
        assert!(leader_address("https://vps.example").is_err());
        assert!(leader_address("http://").is_err());
    }
}
