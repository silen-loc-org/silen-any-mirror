//! SQLite-backed storage. The device store holds this machine's threads and the outbox.
//! The leader store holds the change log that devices pull from.
#![forbid(unsafe_code)]

pub mod common;
pub mod device;
mod error;
pub mod leader;

pub use common::{thread_from_row, thread_values};
pub use device::{DeviceStore, OutboxRow};
pub use error::StoreError;
pub use leader::{Change, LeaderStore, PushAck, PushRow};
