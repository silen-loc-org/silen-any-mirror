//! The leader's store: an append-only change log, thread ownership, and per-device push progress.
use std::path::Path;

use any_core::{DeviceId, Thread};
use any_sqlite::{Connection, SqlError};

use crate::common::{migrate, thread_from_row, thread_values};
use crate::error::StoreError;

const LEADER_SCHEMA_V1: &str = "
CREATE TABLE devices (
    id TEXT PRIMARY KEY,
    last_device_seq INTEGER NOT NULL
);
CREATE TABLE threads (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL
);
CREATE TABLE changes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL,
    repo TEXT NOT NULL,
    title TEXT NOT NULL,
    clone_path TEXT NOT NULL,
    status TEXT NOT NULL,
    owner TEXT NOT NULL,
    deleted INTEGER NOT NULL
);
";

const INSERT_CHANGE: &str =
    "INSERT INTO changes (thread_id, repo, title, clone_path, status, owner, deleted)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

/// One change pushed by a device. `device_seq` is the device's outbox sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRow {
    /// The device's outbox sequence for this change.
    pub device_seq: i64,
    /// The thread state after the change.
    pub thread: Thread,
}

/// What the leader reports after a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushAck {
    /// Highest device sequence the leader has now processed for this device.
    pub last_device_seq: i64,
    /// Changes refused because another device owns the thread.
    pub rejected: usize,
}

/// One entry in the leader's change log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Leader sequence. Increases with every accepted change.
    pub seq: i64,
    /// The thread state after the change.
    pub thread: Thread,
}

/// The leader's database.
pub struct LeaderStore {
    conn: Connection,
}

impl LeaderStore {
    /// Opens or creates the leader database at `path` and migrates it.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot be opened or migrated.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
        migrate(&conn, LEADER_SCHEMA_V1)?;
        Ok(Self { conn })
    }

    /// Accepts a batch of changes from `device`, in device-sequence order.
    ///
    /// Rows at or below the device's last accepted sequence are skipped, so a
    /// retried push does nothing twice. A row for a thread that another device
    /// owns is counted as rejected.
    ///
    /// # Errors
    ///
    /// Returns an error if the transaction fails. Nothing is applied in that case.
    pub fn accept_push(&self, device: &DeviceId, rows: &[PushRow]) -> Result<PushAck, StoreError> {
        let ack = self.conn.transaction(|tx| {
            let mut last = last_device_seq(tx, device)?;
            let mut rejected = 0;
            for row in rows {
                if row.device_seq <= last {
                    continue;
                }
                last = row.device_seq;
                if row.thread.owner != *device {
                    rejected += 1;
                    continue;
                }
                if !claim_thread(tx, device, &row.thread)? {
                    rejected += 1;
                    continue;
                }
                tx.execute(INSERT_CHANGE, &thread_values(&row.thread))?;
            }
            tx.execute(
                "INSERT INTO devices (id, last_device_seq) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET last_device_seq = excluded.last_device_seq",
                &[device.as_str().into(), last.into()],
            )?;
            Ok(PushAck {
                last_device_seq: last,
                rejected,
            })
        })?;
        Ok(ack)
    }

    /// Returns changes after `after_seq`, oldest first, at most `limit` rows.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a stored row is invalid.
    pub fn changes_after(&self, after_seq: i64, limit: i64) -> Result<Vec<Change>, StoreError> {
        self.conn
            .query(
                "SELECT seq, thread_id, repo, title, clone_path, status, owner, deleted
                 FROM changes WHERE seq > ?1 ORDER BY seq LIMIT ?2",
                &[after_seq.into(), limit.into()],
            )?
            .iter()
            .map(|row| {
                Ok(Change {
                    seq: row.int(0)?,
                    thread: thread_from_row(row, 1)?,
                })
            })
            .collect()
    }
}

fn last_device_seq(tx: &Connection, device: &DeviceId) -> Result<i64, SqlError> {
    let rows = tx.query(
        "SELECT last_device_seq FROM devices WHERE id = ?1",
        &[device.as_str().into()],
    )?;
    rows.first().map_or(Ok(0), |row| row.int(0))
}

/// Records `device` as the owner of a new thread, or checks it already owns it.
/// Returns `false` if another device owns the thread.
fn claim_thread(tx: &Connection, device: &DeviceId, thread: &Thread) -> Result<bool, SqlError> {
    let rows = tx.query(
        "SELECT owner FROM threads WHERE id = ?1",
        &[thread.id.as_str().into()],
    )?;
    if let Some(row) = rows.first() {
        return Ok(row.text(0)? == device.as_str());
    }
    tx.execute(
        "INSERT INTO threads (id, owner) VALUES (?1, ?2)",
        &[thread.id.as_str().into(), device.as_str().into()],
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::Path;

    use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};

    use super::{LeaderStore, PushRow};

    type TestResult = Result<(), Box<dyn Error>>;

    fn device(fill: char) -> Result<DeviceId, Box<dyn Error>> {
        Ok(DeviceId::parse(&fill.to_string().repeat(32))?)
    }

    fn thread(owner: &DeviceId, id: &ThreadId, deleted: bool) -> Thread {
        Thread {
            id: id.clone(),
            repo: "/srv/app".to_owned(),
            title: "t".to_owned(),
            clone_path: "/clones/t".to_owned(),
            status: ThreadStatus::Ready,
            owner: owner.clone(),
            deleted,
        }
    }

    #[test]
    fn push_is_idempotent_by_device_sequence() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        let alice = device('a')?;
        let id = ThreadId::generate()?;
        let rows = vec![PushRow {
            device_seq: 1,
            thread: thread(&alice, &id, false),
        }];

        let first = store.accept_push(&alice, &rows)?;
        let retried = store.accept_push(&alice, &rows)?;

        assert_eq!(first.last_device_seq, 1);
        assert_eq!(retried.last_device_seq, 1);
        assert_eq!(
            store.changes_after(0, 10)?.len(),
            1,
            "retry must not duplicate"
        );
        Ok(())
    }

    #[test]
    fn non_owner_cannot_write_a_thread() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        let alice = device('a')?;
        let bob = device('b')?;
        let id = ThreadId::generate()?;
        store.accept_push(
            &alice,
            &[PushRow {
                device_seq: 1,
                thread: thread(&alice, &id, false),
            }],
        )?;

        let ack = store.accept_push(
            &bob,
            &[PushRow {
                device_seq: 1,
                thread: thread(&bob, &id, true),
            }],
        )?;

        assert_eq!(ack.rejected, 1);
        assert_eq!(store.changes_after(0, 10)?.len(), 1);
        Ok(())
    }

    #[test]
    fn changes_come_back_in_order_after_a_cursor() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        let alice = device('a')?;
        let rows: Vec<PushRow> = (1..=3)
            .map(|seq| -> Result<PushRow, Box<dyn Error>> {
                Ok(PushRow {
                    device_seq: seq,
                    thread: thread(&alice, &ThreadId::generate()?, false),
                })
            })
            .collect::<Result<_, _>>()?;
        store.accept_push(&alice, &rows)?;

        let after_first = store.changes_after(1, 10)?;
        assert_eq!(
            after_first.iter().map(|c| c.seq).collect::<Vec<_>>(),
            [2, 3]
        );
        Ok(())
    }
}
