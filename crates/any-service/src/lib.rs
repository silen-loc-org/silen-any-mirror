//! Background service pieces for one device and for the leader.
#![forbid(unsafe_code)]

mod error;
mod leader;
mod local;
mod sync;
mod threads;

use std::sync::{Mutex, MutexGuard, PoisonError};

pub use error::ServiceError;
pub use leader::{route_leader, serve_leader, serve_leader_on};
pub use local::{acquire_lock, route, serve_local};
pub use sync::{SyncError, SyncReport, spawn_sync_loop, sync_once};
pub use threads::Service;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
