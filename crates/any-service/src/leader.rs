//! The leader's HTTP API: accepts pushes from devices and serves the change log.
use std::io::{self, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use any_core::{DeviceId, sha256_hex};
use any_protocol::sync::{ack_line, parse_sequenced_line, sequenced_line};
use any_protocol::{
    Method, ProtocolError, Request, Response, decode_record, encode_record, read_body, read_head,
    write_response,
};
use any_store::{LeaderStore, PushRow};

use crate::locked;

const PAGE_LIMIT: i64 = 500;
/// Connections served at once. Extra connections get `503` straight away.
const MAX_CONNECTIONS: usize = 64;
/// How long a connection may stay silent before the leader drops it.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Binds `listen` and serves the leader API until the process exits.
///
/// # Errors
///
/// Returns an error if the address cannot be bound.
pub fn serve_leader(listen: &str, store: LeaderStore) -> io::Result<()> {
    serve_leader_on(&TcpListener::bind(listen)?, store)
}

/// Serves the leader API on an already bound listener.
///
/// # Errors
///
/// Returns an error if accepting connections fails in a way that stops the loop.
pub fn serve_leader_on(listener: &TcpListener, store: LeaderStore) -> io::Result<()> {
    let store = Arc::new(Mutex::new(store));
    let open = Arc::new(AtomicUsize::new(0));
    for accepted in listener.incoming() {
        let Ok(mut stream) = accepted else {
            continue;
        };
        stream.set_read_timeout(Some(IO_TIMEOUT)).ok();
        stream.set_write_timeout(Some(IO_TIMEOUT)).ok();
        if open.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::AcqRel);
            write_response(&mut stream, &Response::new(503, "too many connections")).ok();
            continue;
        }
        let slot = Slot(Arc::clone(&open));
        let store = Arc::clone(&store);
        thread::spawn(move || {
            let _slot = slot;
            serve_connection(&mut stream, &store).ok();
        });
    }
    Ok(())
}

/// Frees a connection slot when the connection's thread ends, however it ends.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Serves one connection. The key is checked before the body is read, so an unauthorized
/// client cannot make the leader buffer a large body.
fn serve_connection<S: Read + Write>(
    stream: &mut S,
    store: &Mutex<LeaderStore>,
) -> Result<(), ProtocolError> {
    let mut reader = BufReader::new(&mut *stream);
    let (mut request, length) = match read_head(&mut reader) {
        Ok(Some(head)) => head,
        Ok(None) => return Ok(()),
        Err(err) => {
            drop(reader);
            write_response(stream, &Response::new(400, err.to_string()))?;
            return Err(err);
        }
    };
    let checked = authenticate(&locked(store), &request);
    let device = match checked {
        Ok(device) => device,
        Err(response) => {
            drop(reader);
            write_response(stream, &response)?;
            return Ok(());
        }
    };
    let body = read_body(&mut reader, length);
    drop(reader);
    request.body = body?;
    let response = dispatch(&locked(store), device.as_ref(), &request);
    write_response(stream, &response)?;
    Ok(())
}

/// Routes one leader request, checking the device key first. Health needs no key.
#[must_use]
pub fn route_leader(store: &LeaderStore, request: &Request) -> Response {
    match authenticate(store, request) {
        Ok(device) => dispatch(store, device.as_ref(), request),
        Err(response) => response,
    }
}

/// Returns the device that owns the key in this request. `None` for the health check.
/// The `x-device-id` header must name that same device.
fn authenticate(store: &LeaderStore, request: &Request) -> Result<Option<DeviceId>, Response> {
    if request.method == Method::Get && path_of(&request.path) == "/v1/health" {
        return Ok(None);
    }
    let Some(token) = request.bearer_token() else {
        return Err(Response::new(401, "missing API key"));
    };
    let key_owner = store
        .device_for_key_hash(&sha256_hex(token.as_bytes()))
        .map_err(|err| Response::new(500, err.to_string()))?
        .ok_or_else(|| Response::new(401, "unknown API key"))?;
    let claimed = request
        .header("x-device-id")
        .ok_or_else(|| Response::new(400, "missing x-device-id header"))?;
    let claimed = DeviceId::parse(claimed).map_err(|err| Response::new(400, err.to_string()))?;
    if claimed != key_owner {
        return Err(Response::new(401, "this key belongs to another device"));
    }
    store
        .touch_device(&key_owner, unix_now())
        .map_err(|err| Response::new(500, err.to_string()))?;
    Ok(Some(key_owner))
}

fn dispatch(store: &LeaderStore, device: Option<&DeviceId>, request: &Request) -> Response {
    let (path, query) = split_target(&request.path);
    match (request.method, path, device) {
        (Method::Get, "/v1/health", _) => Response::new(200, "ok"),
        (Method::Post, "/v1/push", Some(device)) => push(store, device, request),
        (Method::Get, "/v1/changes", Some(device)) => changes(store, device, query),
        (Method::Get, "/v1/devices", Some(_)) => devices(store),
        _ => Response::new(404, "no such route"),
    }
}

fn path_of(target: &str) -> &str {
    split_target(target).0
}

fn split_target(target: &str) -> (&str, &str) {
    target.split_once('?').unwrap_or((target, ""))
}

fn push(store: &LeaderStore, device: &DeviceId, request: &Request) -> Response {
    let body = String::from_utf8_lossy(&request.body);
    let mut rows = Vec::new();
    for line in body.lines().filter(|line| !line.is_empty()) {
        match parse_sequenced_line(line) {
            Ok((device_seq, thread)) => rows.push(PushRow { device_seq, thread }),
            Err(err) => return Response::new(400, err.to_string()),
        }
    }
    match store.accept_push(device, &rows) {
        Ok(ack) => Response::new(200, ack_line(ack.last_device_seq, ack.rejected)),
        Err(err) => Response::new(500, err.to_string()),
    }
}

fn changes(store: &LeaderStore, device: &DeviceId, query: &str) -> Response {
    let mut after: i64 = 0;
    let mut limit: i64 = PAGE_LIMIT;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("after", value)) => match value.parse() {
                Ok(parsed) => after = parsed,
                Err(_) => return Response::new(400, "after must be a number"),
            },
            Some(("limit", value)) => match value.parse::<i64>() {
                Ok(parsed) => limit = parsed.clamp(1, PAGE_LIMIT),
                Err(_) => return Response::new(400, "limit must be a number"),
            },
            _ => {}
        }
    }
    if let Err(err) = store.record_pull(device, after) {
        return Response::new(500, err.to_string());
    }
    if let Err(err) = store.compact() {
        return Response::new(500, err.to_string());
    }
    match store.changes_after(after, limit) {
        Ok(changes) => {
            let lines: Vec<String> = changes
                .iter()
                .map(|change| sequenced_line(change.seq, &change.thread))
                .collect();
            Response::new(200, lines.join("\n"))
        }
        Err(err) => Response::new(500, err.to_string()),
    }
}

fn devices(store: &LeaderStore) -> Response {
    match store.devices() {
        Ok(devices) => {
            let lines: Vec<String> = devices
                .iter()
                .map(|device| {
                    encode_record(&[
                        device.id.as_str(),
                        &device.name,
                        &device.last_seen.to_string(),
                    ])
                })
                .collect();
            Response::new(200, lines.join("\n"))
        }
        Err(err) => Response::new(500, err.to_string()),
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(0))
}

/// Parses the body of `GET /v1/devices`: one `id, name, last seen` record per line.
///
/// # Errors
///
/// Returns an error if a line is not a valid record or the id or time is invalid.
pub fn parse_devices(text: &str) -> Result<Vec<(DeviceId, String, i64)>, ProtocolError> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| match decode_record(line)?.as_slice() {
            [id, name, seen] => {
                let id =
                    DeviceId::parse(id).map_err(|err| ProtocolError::Malformed(err.to_string()))?;
                let seen = seen
                    .parse()
                    .map_err(|_| ProtocolError::Malformed(format!("bad time `{seen}`")))?;
                Ok((id, name.clone(), seen))
            }
            _ => Err(ProtocolError::Malformed(format!(
                "bad device record `{line}`"
            ))),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io::{self, Cursor, Read, Write};

    use std::path::Path;
    use std::sync::Mutex;

    use any_core::{DeviceId, sha256_hex};
    use any_protocol::{Method, Request};
    use any_store::LeaderStore;

    use super::{parse_devices, route_leader, serve_connection};

    type TestResult = Result<(), Box<dyn Error>>;

    const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn device(fill: char) -> Result<DeviceId, Box<dyn Error>> {
        Ok(DeviceId::parse(&fill.to_string().repeat(32))?)
    }

    fn store_with_device(id: &DeviceId, key: &str) -> Result<LeaderStore, Box<dyn Error>> {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        store.add_device(id, "laptop", &sha256_hex(key.as_bytes()))?;
        Ok(store)
    }

    fn changes(device: &DeviceId, key: &str) -> Request {
        Request::new(Method::Get, "/v1/changes", Vec::new())
            .with_header("authorization", format!("Bearer {key}"))
            .with_header("x-device-id", device.as_str())
    }

    #[test]
    fn missing_or_unknown_key_is_unauthorized() -> TestResult {
        let alice = device('a')?;
        let store = store_with_device(&alice, KEY)?;
        let anonymous = Request::new(Method::Get, "/v1/changes", Vec::new());
        assert_eq!(route_leader(&store, &anonymous).status, 401);

        let wrong = changes(
            &alice,
            "2222222222222222222222222222222222222222222222222222222222222222",
        );
        assert_eq!(route_leader(&store, &wrong).status, 401);

        assert_eq!(route_leader(&store, &changes(&alice, KEY)).status, 200);
        Ok(())
    }

    #[test]
    fn a_key_cannot_act_as_another_device() -> TestResult {
        let alice = device('a')?;
        let bob = device('b')?;
        let store = store_with_device(&alice, KEY)?;
        let spoofed = changes(&bob, KEY);
        assert_eq!(route_leader(&store, &spoofed).status, 401);
        Ok(())
    }

    #[test]
    fn missing_device_header_is_refused() -> TestResult {
        let alice = device('a')?;
        let store = store_with_device(&alice, KEY)?;
        let request = Request::new(Method::Get, "/v1/changes", Vec::new())
            .with_header("authorization", format!("Bearer {KEY}"));
        assert_eq!(route_leader(&store, &request).status, 400);
        Ok(())
    }

    #[test]
    fn health_needs_no_key() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        let health = Request::new(Method::Get, "/v1/health", Vec::new());
        assert_eq!(route_leader(&store, &health).status, 200);
        Ok(())
    }

    #[test]
    fn bad_key_is_refused_before_the_body_is_read() -> TestResult {
        let alice = device('a')?;
        let store = Mutex::new(store_with_device(&alice, KEY)?);
        let head = format!(
            "POST /v1/push HTTP/1.1\r\nAuthorization: Bearer nope\r\nX-Device-Id: {alice}\r\nContent-Length: 999999\r\n\r\n"
        );
        let mut stream = Duplex {
            input: Cursor::new(head.into_bytes()),
            output: Vec::new(),
        };
        serve_connection(&mut stream, &store).ok();
        let reply = String::from_utf8_lossy(&stream.output).into_owned();
        assert!(reply.starts_with("HTTP/1.1 401"), "got {reply}");
        Ok(())
    }

    #[test]
    fn devices_lists_names_and_round_trips() -> TestResult {
        let alice = device('a')?;
        let store = store_with_device(&alice, KEY)?;
        let response = route_leader(
            &store,
            &Request::new(Method::Get, "/v1/devices", Vec::new())
                .with_header("authorization", format!("Bearer {KEY}"))
                .with_header("x-device-id", alice.as_str()),
        );
        assert_eq!(response.status, 200);
        let parsed = parse_devices(&response.text())?;
        assert_eq!(parsed.len(), 1);
        let (id, name, seen) = parsed.first().ok_or("no device")?;
        assert_eq!((id, name.as_str()), (&alice, "laptop"));
        assert!(*seen > 0, "the request itself counts as a sighting");
        Ok(())
    }

    struct Duplex {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}
