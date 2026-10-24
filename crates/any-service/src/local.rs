use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use any_protocol::thread::thread_record;
use any_protocol::{Method, Request, Response, decode_record, serve_once};

use crate::{Service, ServiceError, locked};

/// Takes an exclusive lock on `path`. A running service holds it for its whole life.
///
/// # Errors
///
/// Returns an error if the file cannot be opened, or if another service holds the lock.
pub fn acquire_lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "another any service is already running",
        )),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// Serves the local API on `socket` until the process exits. Each connection
/// runs on its own thread; the service itself is shared behind a mutex.
///
/// The caller must hold the lock from [`acquire_lock`]. A stale socket file is
/// removed before binding.
///
/// # Errors
///
/// Returns an error if the socket cannot be removed or bound.
pub fn serve_local(socket: &Path, service: Service) -> io::Result<()> {
    match fs::remove_file(socket) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(socket)?;
    let service = Arc::new(Mutex::new(service));
    for accepted in listener.incoming() {
        let Ok(mut stream) = accepted else {
            continue;
        };
        let service = Arc::clone(&service);
        thread::spawn(move || {
            serve_once(&mut stream, |request| route(&locked(&service), request)).ok();
        });
    }
    Ok(())
}

/// Routes one request to a thread operation and builds the response.
#[must_use]
pub fn route(service: &Service, request: &Request) -> Response {
    let segments: Vec<&str> = request.path.trim_matches('/').split('/').collect();
    match (request.method, segments.as_slice()) {
        (Method::Get, ["v1", "threads"]) => list(service),
        (Method::Post, ["v1", "threads"]) => create(service, request),
        (Method::Delete, ["v1", "threads", id]) => delete(service, id),
        (Method::Post, ["v1", "sync"]) => sync(service),
        _ => Response::new(404, "no such route"),
    }
}

fn list(service: &Service) -> Response {
    match service.list_threads() {
        Ok(threads) => {
            let lines: Vec<String> = threads.iter().map(thread_record).collect();
            Response::new(200, lines.join("\n"))
        }
        Err(err) => error_response(&err),
    }
}

fn create(service: &Service, request: &Request) -> Response {
    let body = String::from_utf8_lossy(&request.body).into_owned();
    let fields = match decode_record(body.trim_end_matches('\n')) {
        Ok(fields) => fields,
        Err(err) => return Response::new(400, err.to_string()),
    };
    let [repo, title] = fields.as_slice() else {
        return Response::new(400, "create needs two fields: repo and title");
    };
    match service.create_thread(repo, title) {
        Ok(thread) => Response::new(201, thread_record(&thread)),
        Err(err) => error_response(&err),
    }
}

fn delete(service: &Service, id: &str) -> Response {
    match service.delete_thread(id) {
        Ok(thread) => Response::new(200, thread_record(&thread)),
        Err(err) => error_response(&err),
    }
}

fn sync(service: &Service) -> Response {
    match service.sync() {
        Ok(report) => Response::new(
            200,
            format!("pushed {}, pulled {}", report.pushed, report.pulled),
        ),
        Err(err) => error_response(&err),
    }
}

fn error_response(err: &ServiceError) -> Response {
    let status = match err {
        ServiceError::InvalidId(_) => 400,
        ServiceError::NotFound(_) => 404,
        ServiceError::NotOwner(_) => 409,
        ServiceError::CloneFailed { .. } | ServiceError::NoLeader | ServiceError::NoApiKey => 422,
        ServiceError::Sync(_) => 502,
        ServiceError::Config(_) | ServiceError::Store(_) | ServiceError::Io(_) => 500,
    };
    Response::new(status, err.to_string())
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::PathBuf;

    use any_protocol::thread::thread_from_record;
    use any_protocol::{Method, Request, encode_record};

    use super::{acquire_lock, route};
    use crate::Service;
    use any_config::Config;
    use any_workspace::remove_clone;

    type TestResult = Result<(), Box<dyn Error>>;

    struct Fixture {
        root: PathBuf,
        repo: String,
        service: Service,
    }

    impl Fixture {
        fn new(name: &str) -> Result<Self, Box<dyn Error>> {
            let root =
                std::env::temp_dir().join(format!("any-local-{name}-{}", std::process::id()));
            remove_clone(&root)?;
            let repo = root.join("repo");
            std::fs::create_dir_all(&repo)?;
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg("git init -q -b main . && git -c user.name=test -c user.email=test@example.invalid commit -q --allow-empty -m init")
                .current_dir(&repo)
                .status()?;
            if !status.success() {
                return Err("could not create the fixture repository".into());
            }
            let home = root.join("home").to_string_lossy().into_owned();
            let config = Config::resolve(move |key| {
                (key == "ANY_HOME").then(|| std::ffi::OsString::from(&home))
            })?;
            let service = Service::open(&config)?;
            Ok(Self {
                root,
                repo: repo.to_string_lossy().into_owned(),
                service,
            })
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            remove_clone(&self.root).ok();
        }
    }

    #[test]
    fn create_then_list_over_the_route_table() -> TestResult {
        let fixture = Fixture::new("routes")?;
        let body = encode_record(&[&fixture.repo, "first"]).into_bytes();
        let created = route(
            &fixture.service,
            &Request::new(Method::Post, "/v1/threads", body),
        );
        assert_eq!(created.status, 201);

        let listed = route(
            &fixture.service,
            &Request::new(Method::Get, "/v1/threads", Vec::new()),
        );
        assert_eq!(listed.status, 200);
        let thread = thread_from_record(&listed.text())?;
        assert_eq!(thread.title, "first");
        Ok(())
    }

    #[test]
    fn delete_unknown_thread_is_404() -> TestResult {
        let fixture = Fixture::new("missing")?;
        let response = route(
            &fixture.service,
            &Request::new(
                Method::Delete,
                format!("/v1/threads/{}", "c".repeat(32)),
                Vec::new(),
            ),
        );
        assert_eq!(response.status, 404);
        Ok(())
    }

    #[test]
    fn create_with_wrong_field_count_is_400() -> TestResult {
        let fixture = Fixture::new("badbody")?;
        let body = b"only-one-field".to_vec();
        let response = route(
            &fixture.service,
            &Request::new(Method::Post, "/v1/threads", body),
        );
        assert_eq!(response.status, 400);
        Ok(())
    }

    #[test]
    fn unknown_route_is_404() -> TestResult {
        let fixture = Fixture::new("route404")?;
        let response = route(
            &fixture.service,
            &Request::new(Method::Get, "/v2/nothing", Vec::new()),
        );
        assert_eq!(response.status, 404);
        Ok(())
    }

    #[test]
    fn second_lock_is_refused() -> TestResult {
        let dir = std::env::temp_dir().join(format!("any-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("any.lock");
        let first = acquire_lock(&path)?;
        // A git child forked by another test thread can hold a copy of this descriptor
        // briefly, which delays the release after drop. Hence the retry below.
        let second = acquire_lock(&path);
        assert!(second.is_err());
        drop(first);
        let mut reacquired = false;
        for _ in 0..200 {
            if acquire_lock(&path).is_ok() {
                reacquired = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        remove_clone(&dir)?;
        assert!(reacquired, "lock was not released after drop");
        Ok(())
    }
}
