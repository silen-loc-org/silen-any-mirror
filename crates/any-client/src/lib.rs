//! Client for the local service API over the unix socket.
#![forbid(unsafe_code)]

use std::fmt;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use any_core::Thread;
use any_protocol::status::Status;
use any_protocol::thread::thread_from_record;
use any_protocol::{Method, ProtocolError, Request, Response, encode_record, round_trip};

/// Errors from talking to the local service.
#[derive(Debug)]
pub enum ClientError {
    /// The socket cannot be reached. The service is probably not running.
    Connect(io::Error),
    /// The exchange failed or the response was malformed.
    Protocol(ProtocolError),
    /// The service answered with an error status.
    Server {
        /// HTTP status code.
        status: u16,
        /// The error message from the service.
        message: String,
    },
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(err) => write!(f, "cannot reach the any service: {err}"),
            Self::Protocol(err) => write!(f, "service exchange failed: {err}"),
            Self::Server { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for ClientError {}

/// Talks to the service listening on one unix socket.
pub struct LocalClient {
    socket: PathBuf,
}

impl LocalClient {
    /// Creates a client for the socket at `socket`. No connection is made yet.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    /// Returns the socket path this client connects to.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Returns true if a service is accepting connections.
    #[must_use]
    pub fn is_running(&self) -> bool {
        UnixStream::connect(&self.socket).is_ok()
    }

    /// Lists threads that are not deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be reached or answers with an error.
    pub fn list_threads(&self) -> Result<Vec<Thread>, ClientError> {
        let response = self.call(&Request::new(Method::Get, "/v1/threads", Vec::new()))?;
        response
            .text()
            .lines()
            .filter(|line| !line.is_empty())
            .map(thread_from_record)
            .collect::<Result<_, _>>()
            .map_err(ClientError::Protocol)
    }

    /// Creates a thread from `repo` with `title`.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be reached or the clone fails.
    pub fn create_thread(&self, repo: &str, title: &str) -> Result<Thread, ClientError> {
        let body = encode_record(&[repo, title]).into_bytes();
        let response = self.call(&Request::new(Method::Post, "/v1/threads", body))?;
        thread_from_record(&response.text()).map_err(ClientError::Protocol)
    }

    /// Deletes a thread owned by this device.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be reached or the thread cannot be deleted.
    pub fn delete_thread(&self, id: &str) -> Result<Thread, ClientError> {
        let path = format!("/v1/threads/{id}");
        let response = self.call(&Request::new(Method::Delete, path, Vec::new()))?;
        thread_from_record(&response.text()).map_err(ClientError::Protocol)
    }

    /// Starts the clone of a failed thread again.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be reached, or the thread is not failed or the clone fails again.
    pub fn retry_thread(&self, id: &str) -> Result<Thread, ClientError> {
        let path = format!("/v1/threads/{id}/retry");
        let response = self.call(&Request::new(Method::Post, path, Vec::new()))?;
        thread_from_record(&response.text()).map_err(ClientError::Protocol)
    }

    /// Returns the leader, last sync, and known device names.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be reached or the answer is malformed.
    pub fn status(&self) -> Result<Status, ClientError> {
        let response = self.call(&Request::new(Method::Get, "/v1/status", Vec::new()))?;
        Status::parse(&response.text()).map_err(ClientError::Protocol)
    }

    /// Syncs with the leader now. Returns the service's one-line summary.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be reached or the sync fails.
    pub fn sync(&self) -> Result<String, ClientError> {
        Ok(self
            .call(&Request::new(Method::Post, "/v1/sync", Vec::new()))?
            .text())
    }

    fn call(&self, request: &Request) -> Result<Response, ClientError> {
        let mut stream = UnixStream::connect(&self.socket).map_err(ClientError::Connect)?;
        let response = round_trip(&mut stream, request).map_err(ClientError::Protocol)?;
        if (200..300).contains(&response.status) {
            Ok(response)
        } else {
            Err(ClientError::Server {
                status: response.status,
                message: response.text(),
            })
        }
    }
}
