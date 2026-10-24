use std::fmt;
use std::io;

use any_config::ConfigError;
use any_core::{ParseError, ThreadId};
use any_store::StoreError;
use any_workspace::WorkspaceError;

use crate::sync::SyncError;

/// Errors from thread operations.
#[derive(Debug)]
pub enum ServiceError {
    /// Local storage failed.
    Store(StoreError),
    /// A file system operation failed.
    Io(io::Error),
    /// The id is not a valid thread id.
    InvalidId(ParseError),
    /// No live thread has this id.
    NotFound(ThreadId),
    /// The thread is owned by another device, so this device cannot change it.
    NotOwner(ThreadId),
    /// Configuration could not be read.
    Config(ConfigError),
    /// The thread is still being cloned, so it cannot be changed yet.
    Busy(ThreadId),
    /// Retry was asked for a thread whose clone did not fail.
    NotFailed(ThreadId),
    /// Sync was asked for, but no leader is configured.
    NoLeader,
    /// Sync was asked for, but this device has no key yet.
    NoApiKey,
    /// The sync with the leader failed.
    Sync(SyncError),
    /// The clone failed. The thread is saved with status `failed` and can be deleted.
    CloneFailed {
        /// The failed thread.
        id: ThreadId,
        /// Why the clone failed.
        source: WorkspaceError,
    },
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => write!(f, "{err}"),
            Self::Io(err) => write!(f, "{err}"),
            Self::InvalidId(err) => write!(f, "{err}"),
            Self::NotFound(id) => write!(f, "no thread with id {id}"),
            Self::NotOwner(id) => write!(
                f,
                "thread {id} belongs to another device and cannot be changed here"
            ),
            Self::Config(err) => write!(f, "{err}"),
            Self::Busy(id) => write!(f, "thread {id} is still being cloned"),
            Self::NotFailed(id) => {
                write!(f, "thread {id} did not fail, so there is nothing to retry")
            }
            Self::NoLeader => f.write_str("no leader configured; run `any auth` first"),
            Self::NoApiKey => f.write_str("this device has no key; run `any auth` first"),
            Self::Sync(err) => write!(f, "{err}"),
            Self::CloneFailed { id, source } => {
                write!(f, "thread {id} was saved as failed; clone error: {source}")
            }
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<StoreError> for ServiceError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<io::Error> for ServiceError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<ParseError> for ServiceError {
    fn from(err: ParseError) -> Self {
        Self::InvalidId(err)
    }
}

impl From<SyncError> for ServiceError {
    fn from(err: SyncError) -> Self {
        Self::Sync(err)
    }
}

impl From<ConfigError> for ServiceError {
    fn from(err: ConfigError) -> Self {
        Self::Config(err)
    }
}
