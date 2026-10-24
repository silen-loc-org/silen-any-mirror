//! The leader's store: an append-only change log, thread ownership, per-device keys, and push progress.
use std::path::Path;

use any_core::{DeviceId, Thread};
use any_sqlite::{Connection, SqlError};

use crate::common::{migrate_steps, thread_from_row, thread_values};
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

const LEADER_SCHEMA_V2: &str = "
CREATE TABLE device_keys (
    device_id TEXT PRIMARY KEY,
    key_hash TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    pulled_seq INTEGER NOT NULL DEFAULT 0
);
";

const LEADER_SCHEMA_V3: &str = "
ALTER TABLE device_keys ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;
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

/// A device the leader knows, with the name the operator gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderDevice {
    /// The device id.
    pub id: DeviceId,
    /// The name given when the device was added.
    pub name: String,
    /// Unix time, in seconds, of the device's last authenticated request. 0 if never.
    pub last_seen: i64,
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
        migrate_steps(
            &conn,
            &[LEADER_SCHEMA_V1, LEADER_SCHEMA_V2, LEADER_SCHEMA_V3],
        )?;
        Ok(Self { conn })
    }

    /// Records that `device` made a request at `at` (unix seconds). Never moves backwards.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub fn touch_device(&self, device: &DeviceId, at: i64) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE device_keys SET last_seen = MAX(last_seen, ?2) WHERE device_id = ?1",
            &[device.as_str().into(), at.into()],
        )?;
        Ok(())
    }

    /// Registers a device with the hash of its key.
    ///
    /// # Errors
    ///
    /// Returns an error if the device id or the key hash is already registered, or the write fails.
    pub fn add_device(&self, id: &DeviceId, name: &str, key_hash: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO device_keys (device_id, key_hash, name) VALUES (?1, ?2, ?3)",
            &[id.as_str().into(), key_hash.into(), name.into()],
        )?;
        Ok(())
    }

    /// Lists registered devices, sorted by name.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a stored id is invalid.
    pub fn devices(&self) -> Result<Vec<LeaderDevice>, StoreError> {
        self.conn
            .query(
                "SELECT device_id, name, last_seen FROM device_keys ORDER BY name, device_id",
                &[],
            )?
            .iter()
            .map(|row| {
                Ok(LeaderDevice {
                    id: DeviceId::parse(&row.text(0)?)?,
                    name: row.text(1)?,
                    last_seen: row.int(2)?,
                })
            })
            .collect()
    }

    /// Returns the device that owns the key with this hash, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the stored id is invalid.
    pub fn device_for_key_hash(&self, key_hash: &str) -> Result<Option<DeviceId>, StoreError> {
        let rows = self.conn.query(
            "SELECT device_id FROM device_keys WHERE key_hash = ?1",
            &[key_hash.into()],
        )?;
        rows.first()
            .map(|row| Ok(DeviceId::parse(&row.text(0)?)?))
            .transpose()
    }

    /// Removes a device's key and its pull progress. Returns `false` if the device was not registered.
    ///
    /// Its past changes stay in the log, so its threads keep their last state.
    ///
    /// # Errors
    ///
    /// Returns an error if the delete fails.
    pub fn remove_device(&self, id: &DeviceId) -> Result<bool, StoreError> {
        Ok(self.conn.execute(
            "DELETE FROM device_keys WHERE device_id = ?1",
            &[id.as_str().into()],
        )? > 0)
    }

    /// Records that `device` has applied every change up to `seq`. Never moves backwards.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub fn record_pull(&self, device: &DeviceId, seq: i64) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE device_keys SET pulled_seq = MAX(pulled_seq, ?2) WHERE device_id = ?1",
            &[device.as_str().into(), seq.into()],
        )?;
        Ok(())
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

    /// Drops change rows that every registered device has already passed and that are
    /// superseded by a newer change to the same thread. The newest change for each thread
    /// is always kept, so a device added later still learns every thread's current state.
    ///
    /// Does nothing while no device is registered.
    ///
    /// # Errors
    ///
    /// Returns an error if the delete fails.
    pub fn compact(&self) -> Result<i64, StoreError> {
        let rows = self
            .conn
            .query("SELECT MIN(pulled_seq) FROM device_keys", &[])?;
        let Some(row) = rows.first() else {
            return Ok(0);
        };
        let Ok(floor) = row.int(0) else {
            return Ok(0);
        };
        Ok(self.conn.execute(
            "DELETE FROM changes WHERE seq <= ?1 AND EXISTS (
                SELECT 1 FROM changes newer
                WHERE newer.thread_id = changes.thread_id AND newer.seq > changes.seq
             )",
            &[floor.into()],
        )?)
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

    fn registered(store: &LeaderStore, id: &DeviceId) -> TestResult {
        store.add_device(id, "test", &format!("hash-of-{id}"))?;
        Ok(())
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

    #[test]
    fn duplicate_key_hash_is_refused() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        store.add_device(&device('a')?, "laptop", "same")?;
        assert!(store.add_device(&device('b')?, "desktop", "same").is_err());
        Ok(())
    }

    #[test]
    fn key_hash_maps_to_its_device_until_removed() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        let alice = device('a')?;
        store.add_device(&alice, "laptop", "hash-a")?;
        assert_eq!(store.device_for_key_hash("hash-a")?, Some(alice.clone()));
        assert_eq!(store.device_for_key_hash("other")?, None);
        assert!(store.remove_device(&alice)?);
        assert_eq!(store.device_for_key_hash("hash-a")?, None);
        assert!(!store.remove_device(&alice)?);
        Ok(())
    }

    #[test]
    fn compaction_keeps_the_newest_state_of_every_thread() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        let alice = device('a')?;
        registered(&store, &alice)?;
        let id = ThreadId::generate()?;
        let other = ThreadId::generate()?;
        store.accept_push(
            &alice,
            &[
                PushRow {
                    device_seq: 1,
                    thread: thread(&alice, &id, false),
                },
                PushRow {
                    device_seq: 2,
                    thread: thread(&alice, &other, false),
                },
                PushRow {
                    device_seq: 3,
                    thread: thread(&alice, &id, true),
                },
            ],
        )?;
        store.record_pull(&alice, 3)?;

        assert_eq!(
            store.compact()?,
            1,
            "only the superseded state of `id` goes"
        );
        let kept: Vec<i64> = store.changes_after(0, 10)?.iter().map(|c| c.seq).collect();
        assert_eq!(kept, [2, 3]);
        Ok(())
    }

    #[test]
    fn compaction_waits_for_the_slowest_device() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        let alice = device('a')?;
        let bob = device('b')?;
        registered(&store, &alice)?;
        registered(&store, &bob)?;
        let id = ThreadId::generate()?;
        store.accept_push(
            &alice,
            &[
                PushRow {
                    device_seq: 1,
                    thread: thread(&alice, &id, false),
                },
                PushRow {
                    device_seq: 2,
                    thread: thread(&alice, &id, true),
                },
            ],
        )?;
        store.record_pull(&alice, 2)?;

        assert_eq!(store.compact()?, 0, "bob has not pulled yet");
        store.record_pull(&bob, 2)?;
        assert_eq!(store.compact()?, 1);
        Ok(())
    }

    #[test]
    fn compaction_does_nothing_without_devices() -> TestResult {
        let store = LeaderStore::open(Path::new(":memory:"))?;
        assert_eq!(store.compact()?, 0);
        Ok(())
    }
}
