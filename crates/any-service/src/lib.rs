//! Background service pieces for one device and for the leader.
#![forbid(unsafe_code)]

mod error;
mod leader;
mod local;
mod sync;
mod threads;

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Device state keys written by every sync and read by the status report.
pub(crate) const LAST_SYNC_OK: &str = "last_sync_ok";
pub(crate) const LAST_SYNC_ERROR: &str = "last_sync_error";

/// Held for the whole of every sync, so shutdown can wait for a sync in progress to finish.
pub(crate) static SYNC_GATE: Mutex<()> = Mutex::new(());

pub use error::ServiceError;
pub use leader::{parse_devices, route_leader, serve_leader, serve_leader_on};
pub use local::{acquire_lock, route, serve_local};
pub use sync::{SyncError, SyncReport, spawn_sync_loop, sync_once};
pub use threads::Service;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
