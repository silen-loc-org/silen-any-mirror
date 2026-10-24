//! The leader's HTTP API: accepts pushes from devices and serves the change log.
use std::io;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use any_core::DeviceId;
use any_protocol::sync::{ack_line, parse_sequenced_line, sequenced_line};
use any_protocol::{Method, Request, Response, serve_once};
use any_store::{LeaderStore, PushRow};

use crate::locked;

const PAGE_LIMIT: i64 = 500;

/// Binds `listen` and serves the leader API until the process exits.
///
/// # Errors
///
/// Returns an error if the address cannot be bound.
pub fn serve_leader(listen: &str, store: LeaderStore, api_key: String) -> io::Result<()> {
    serve_leader_on(&TcpListener::bind(listen)?, store, api_key)
}

/// Serves the leader API on an already bound listener.
///
/// # Errors
///
/// Returns an error if accepting connections fails in a way that stops the loop.
pub fn serve_leader_on(
    listener: &TcpListener,
    store: LeaderStore,
    api_key: String,
) -> io::Result<()> {
    let store = Arc::new(Mutex::new(store));
    let api_key = Arc::new(api_key);
    for accepted in listener.incoming() {
        let Ok(mut stream) = accepted else {
            continue;
        };
        let store = Arc::clone(&store);
        let api_key = Arc::clone(&api_key);
        thread::spawn(move || {
            serve_once(&mut stream, |request| {
                route_leader(&locked(&store), &api_key, request)
            })
            .ok();
        });
    }
    Ok(())
}

/// Routes one leader request. Every route except health needs the API key.
#[must_use]
pub fn route_leader(store: &LeaderStore, api_key: &str, request: &Request) -> Response {
    let (path, query) = request
        .path
        .split_once('?')
        .unwrap_or((request.path.as_str(), ""));
    if request.method == Method::Get && path == "/v1/health" {
        return Response::new(200, "ok");
    }
    if !authorized(request, api_key) {
        return Response::new(401, "missing or wrong API key");
    }
    match (request.method, path) {
        (Method::Post, "/v1/push") => push(store, request),
        (Method::Get, "/v1/changes") => changes(store, query),
        _ => Response::new(404, "no such route"),
    }
}

fn authorized(request: &Request, api_key: &str) -> bool {
    request
        .bearer_token()
        .is_some_and(|token| constant_time_eq(token.as_bytes(), api_key.as_bytes()))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn push(store: &LeaderStore, request: &Request) -> Response {
    let Some(device_text) = request.header("x-device-id") else {
        return Response::new(400, "missing x-device-id header");
    };
    let device = match DeviceId::parse(device_text) {
        Ok(device) => device,
        Err(err) => return Response::new(400, err.to_string()),
    };
    let body = String::from_utf8_lossy(&request.body);
    let mut rows = Vec::new();
    for line in body.lines().filter(|line| !line.is_empty()) {
        match parse_sequenced_line(line) {
            Ok((device_seq, thread)) => rows.push(PushRow { device_seq, thread }),
            Err(err) => return Response::new(400, err.to_string()),
        }
    }
    match store.accept_push(&device, &rows) {
        Ok(ack) => Response::new(200, ack_line(ack.last_device_seq, ack.rejected)),
        Err(err) => Response::new(500, err.to_string()),
    }
}

fn changes(store: &LeaderStore, query: &str) -> Response {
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

#[cfg(test)]
mod tests {
    use std::error::Error;

    use any_protocol::{Method, Request};
    use any_store::LeaderStore;

    use super::route_leader;

    type TestResult = Result<(), Box<dyn Error>>;

    #[test]
    fn missing_or_wrong_key_is_unauthorized() -> TestResult {
        let store = LeaderStore::open(std::path::Path::new(":memory:"))?;
        let anonymous = Request::new(Method::Get, "/v1/changes", Vec::new());
        assert_eq!(route_leader(&store, "secret", &anonymous).status, 401);

        let wrong = anonymous
            .clone()
            .with_header("authorization", "Bearer nope");
        assert_eq!(route_leader(&store, "secret", &wrong).status, 401);

        let right = anonymous.with_header("authorization", "Bearer secret");
        assert_eq!(route_leader(&store, "secret", &right).status, 200);
        Ok(())
    }

    #[test]
    fn health_needs_no_key() -> TestResult {
        let store = LeaderStore::open(std::path::Path::new(":memory:"))?;
        let health = Request::new(Method::Get, "/v1/health", Vec::new());
        assert_eq!(route_leader(&store, "secret", &health).status, 200);
        Ok(())
    }
}
