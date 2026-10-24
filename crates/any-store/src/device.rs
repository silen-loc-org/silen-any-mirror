//! The store on one device: its threads, the outbox of changes to push, and sync state.
use std::path::Path;

use any_core::{DeviceId, Thread, ThreadId};
use any_sqlite::{Connection, Value};

use crate::common::{THREAD_COLUMNS, UPSERT_THREAD, migrate_steps, thread_from_row, thread_values};
use crate::error::StoreError;

const DEVICE_SCHEMA_V2: &str = "
CREATE TABLE device_names (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL
);
";

const DEVICE_SCHEMA_V3: &str = "
ALTER TABLE device_names ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;
";

const DEVICE_SCHEMA_V4: &str = "
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL
);
";

const DEVICE_SCHEMA_V1: &str = "
CREATE TABLE threads (
    id TEXT PRIMARY KEY,
    repo TEXT NOT NULL,
    title TEXT NOT NULL,
    clone_path TEXT NOT NULL,
    status TEXT NOT NULL,
    owner TEXT NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL,
    repo TEXT NOT NULL,
    title TEXT NOT NULL,
    clone_path TEXT NOT NULL,
    status TEXT NOT NULL,
    owner TEXT NOT NULL,
    deleted INTEGER NOT NULL
);
CREATE TABLE sync_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

const INSERT_OUTBOX: &str =
    "INSERT INTO outbox (thread_id, repo, title, clone_path, status, owner, deleted)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

const DEVICE_ID_KEY: &str = "device_id";
const PULL_CURSOR_KEY: &str = "pull_cursor";

/// One queued change, waiting to be pushed to the leader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRow {
    /// Device-local sequence number. Increases with every local change.
    pub seq: i64,
    /// The thread state after the change.
    pub thread: Thread,
}

/// The store on one device.
pub struct DeviceStore {
    conn: Connection,
}

impl DeviceStore {
    /// Opens or creates the device database at `path` and migrates it.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot be opened or migrated.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
        migrate_steps(
            &conn,
            &[
                DEVICE_SCHEMA_V1,
                DEVICE_SCHEMA_V2,
                DEVICE_SCHEMA_V3,
                DEVICE_SCHEMA_V4,
            ],
        )?;
        Ok(Self { conn })
    }

    /// Replaces this device's id with `id`, as set by `any auth`. The id can only change
    /// before the device has any threads or queued changes, because those belong to the old id.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Refused`] if the device already has threads or queued changes.
    pub fn adopt_device_id(&self, id: &DeviceId) -> Result<(), StoreError> {
        let rows = self.conn.query(
            "SELECT (SELECT COUNT(*) FROM threads) + (SELECT COUNT(*) FROM outbox)",
            &[],
        )?;
        let used = match rows.first() {
            Some(row) => row.int(0)?,
            None => 0,
        };
        if used > 0 {
            return Err(StoreError::Refused(
                "this device already has threads or queued changes, so its id cannot change"
                    .to_owned(),
            ));
        }
        self.conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[DEVICE_ID_KEY.into(), id.as_str().into()],
        )?;
        Ok(())
    }

    /// Replaces the table of known devices with `devices`, as `(id, name, last seen)`.
    ///
    /// # Errors
    ///
    /// Returns an error if the write fails. The old table stays in place in that case.
    pub fn replace_devices(&self, devices: &[(DeviceId, String, i64)]) -> Result<(), StoreError> {
        self.conn.transaction(|tx| {
            tx.execute("DELETE FROM device_names", &[])?;
            for (id, name, last_seen) in devices {
                tx.execute(
                    "INSERT INTO device_names (id, name, last_seen) VALUES (?1, ?2, ?3)",
                    &[
                        id.as_str().into(),
                        name.as_str().into(),
                        (*last_seen).into(),
                    ],
                )?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Returns every known device as `(id, name, last seen)`, sorted by name.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a stored id is invalid.
    pub fn devices(&self) -> Result<Vec<(DeviceId, String, i64)>, StoreError> {
        self.conn
            .query(
                "SELECT id, name, last_seen FROM device_names ORDER BY name, id",
                &[],
            )?
            .iter()
            .map(|row| Ok((DeviceId::parse(&row.text(0)?)?, row.text(1)?, row.int(2)?)))
            .collect()
    }

    /// Returns a value stored with [`DeviceStore::set_state`].
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub fn state(&self, key: &str) -> Result<Option<String>, StoreError> {
        let rows = self
            .conn
            .query("SELECT value FROM sync_state WHERE key = ?1", &[key.into()])?;
        rows.first().map(|row| Ok(row.text(0)?)).transpose()
    }

    /// Stores a value under `key`, replacing any earlier one.
    ///
    /// # Errors
    ///
    /// Returns an error if the write fails.
    pub fn set_state(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[key.into(), value.into()],
        )?;
        Ok(())
    }

    /// Returns this device's id, creating and saving it on first use.
    ///
    /// # Errors
    ///
    /// Returns an error if the id cannot be generated or the database fails.
    pub fn device_id(&self) -> Result<DeviceId, StoreError> {
        let rows = self.conn.query(
            "SELECT value FROM sync_state WHERE key = ?1",
            &[DEVICE_ID_KEY.into()],
        )?;
        if let Some(row) = rows.first() {
            return Ok(DeviceId::parse(&row.text(0)?)?);
        }
        let id = DeviceId::generate()?;
        self.conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)",
            &[DEVICE_ID_KEY.into(), id.as_str().into()],
        )?;
        Ok(id)
    }

    /// Saves a new thread and queues it for sync, in one transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if either write fails. Nothing is saved in that case.
    pub fn create_thread(&self, thread: &Thread) -> Result<(), StoreError> {
        self.write_with_outbox(thread)
    }

    /// Saves a changed thread (for example a new status) and queues it for sync, in one transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if either write fails. Nothing is saved in that case.
    pub fn update_thread(&self, thread: &Thread) -> Result<(), StoreError> {
        self.write_with_outbox(thread)
    }

    /// Returns one thread by id, including tombstones.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the stored row is invalid.
    pub fn get_thread(&self, id: &ThreadId) -> Result<Option<Thread>, StoreError> {
        let sql = format!("SELECT {THREAD_COLUMNS} FROM threads WHERE id = ?1");
        let rows = self.conn.query(&sql, &[id.as_str().into()])?;
        rows.first().map(|row| thread_from_row(row, 0)).transpose()
    }

    /// Marks a thread deleted and queues the tombstone for sync, in one transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if either write fails. Nothing is saved in that case.
    pub fn mark_deleted(&self, thread: &Thread) -> Result<(), StoreError> {
        let mut tombstone = thread.clone();
        tombstone.deleted = true;
        self.write_with_outbox(&tombstone)
    }

    /// Lists threads that are not deleted, newest first.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a stored row is invalid.
    pub fn list_threads(&self) -> Result<Vec<Thread>, StoreError> {
        let sql =
            format!("SELECT {THREAD_COLUMNS} FROM threads WHERE deleted = 0 ORDER BY rowid DESC");
        self.conn
            .query(&sql, &[])?
            .iter()
            .map(|row| thread_from_row(row, 0))
            .collect()
    }

    /// Returns queued changes after `after_seq`, oldest first, at most `limit` rows.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a stored row is invalid.
    pub fn outbox_after(&self, after_seq: i64, limit: i64) -> Result<Vec<OutboxRow>, StoreError> {
        self.conn
            .query(
                "SELECT seq, thread_id, repo, title, clone_path, status, owner, deleted
                 FROM outbox WHERE seq > ?1 ORDER BY seq LIMIT ?2",
                &[after_seq.into(), limit.into()],
            )?
            .iter()
            .map(|row| {
                Ok(OutboxRow {
                    seq: row.int(0)?,
                    thread: thread_from_row(row, 1)?,
                })
            })
            .collect()
    }

    /// Removes outbox rows the leader has accepted, up to and including `up_to`.
    ///
    /// # Errors
    ///
    /// Returns an error if the delete fails.
    pub fn ack_outbox(&self, up_to: i64) -> Result<(), StoreError> {
        self.conn
            .execute("DELETE FROM outbox WHERE seq <= ?1", &[up_to.into()])?;
        Ok(())
    }

    /// Applies a thread state that another device owns. Threads this device owns are never overwritten.
    ///
    /// Returns `true` if the state was applied.
    ///
    /// # Errors
    ///
    /// Returns an error if this device's id cannot be read or the write fails.
    pub fn apply_remote(&self, thread: &Thread) -> Result<bool, StoreError> {
        if thread.owner == self.device_id()? {
            return Ok(false);
        }
        self.conn.execute(UPSERT_THREAD, &thread_values(thread))?;
        Ok(true)
    }

    /// Returns the last leader sequence this device has pulled.
    ///
    /// # Errors
    ///
    /// Returns an error if the value cannot be read or does not parse.
    pub fn pull_cursor(&self) -> Result<i64, StoreError> {
        let rows = self.conn.query(
            "SELECT value FROM sync_state WHERE key = ?1",
            &[PULL_CURSOR_KEY.into()],
        )?;
        match rows.first() {
            Some(row) => Ok(row.text(0)?.parse().unwrap_or(0)),
            None => Ok(0),
        }
    }

    /// Saves the last leader sequence this device has pulled.
    ///
    /// # Errors
    ///
    /// Returns an error if the write fails.
    pub fn set_pull_cursor(&self, seq: i64) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[PULL_CURSOR_KEY.into(), Value::Text(seq.to_string())],
        )?;
        Ok(())
    }

    /// Appends a message to a thread's conversation.
    ///
    /// # Errors
    ///
    /// Returns an error if the write fails.
    pub fn append_message(
        &self,
        thread_id: &ThreadId,
        role: &str,
        content: &str,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO messages (thread_id, role, content) VALUES (?1, ?2, ?3)",
            &[thread_id.as_str().into(), role.into(), content.into()],
        )?;
        Ok(())
    }

    /// Returns the messages of a thread in order.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub fn messages(&self, thread_id: &ThreadId) -> Result<Vec<(String, String)>, StoreError> {
        self.conn
            .query(
                "SELECT role, content FROM messages WHERE thread_id = ?1 ORDER BY id",
                &[thread_id.as_str().into()],
            )?
            .iter()
            .map(|row| Ok((row.text(0)?, row.text(1)?)))
            .collect()
    }

    fn write_with_outbox(&self, thread: &Thread) -> Result<(), StoreError> {
        self.conn.transaction(|tx| {
            tx.execute(UPSERT_THREAD, &thread_values(thread))?;
            tx.execute(INSERT_OUTBOX, &thread_values(thread))?;
            Ok(())
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::Path;

    use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};

    use super::DeviceStore;
    use crate::error::StoreError;

    type TestResult = Result<(), Box<dyn Error>>;

    fn memory_store() -> Result<DeviceStore, StoreError> {
        DeviceStore::open(Path::new(":memory:"))
    }

    fn thread_owned_by(owner: &DeviceId) -> Result<Thread, Box<dyn Error>> {
        Ok(Thread {
            id: ThreadId::generate()?,
            repo: "/srv/repos/web-app".to_owned(),
            title: "fix login redirect".to_owned(),
            clone_path: "/home/me/.local/share/any/clones/x".to_owned(),
            status: ThreadStatus::Ready,
            owner: owner.clone(),
            deleted: false,
        })
    }

    #[test]
    fn device_id_is_created_once_and_reused() -> TestResult {
        let path = std::env::temp_dir().join(format!("any-store-{}.db", ThreadId::generate()?));
        let first = DeviceStore::open(&path)?.device_id()?;
        let second = DeviceStore::open(&path)?.device_id()?;
        assert_eq!(first, second);
        std::fs::remove_file(&path)?;
        Ok(())
    }

    #[test]
    fn created_thread_is_listed_and_queued_for_sync() -> TestResult {
        let store = memory_store()?;
        let owner = store.device_id()?;
        let thread = thread_owned_by(&owner)?;
        store.create_thread(&thread)?;

        assert_eq!(store.list_threads()?, vec![thread.clone()]);

        let queued = store.outbox_after(0, 10)?;
        assert_eq!(queued.len(), 1);
        let first = queued.first().ok_or("empty outbox")?;
        assert_eq!(first.thread, thread);
        assert_eq!(first.seq, 1);
        Ok(())
    }

    #[test]
    fn outbox_after_skips_already_seen_rows_and_ack_removes_rows() -> TestResult {
        let store = memory_store()?;
        let owner = store.device_id()?;
        store.create_thread(&thread_owned_by(&owner)?)?;
        store.create_thread(&thread_owned_by(&owner)?)?;
        let later = store.outbox_after(1, 10)?;
        assert_eq!(later.len(), 1);
        assert_eq!(later.first().map(|row| row.seq), Some(2));

        store.ack_outbox(1)?;
        let remaining = store.outbox_after(0, 10)?;
        assert_eq!(remaining.iter().map(|row| row.seq).collect::<Vec<_>>(), [2]);
        Ok(())
    }

    #[test]
    fn remote_threads_are_applied_but_own_threads_are_not_overwritten() -> TestResult {
        let store = memory_store()?;
        let me = store.device_id()?;
        let other = DeviceId::parse(&"e".repeat(32))?;

        let remote = thread_owned_by(&other)?;
        assert!(store.apply_remote(&remote)?);
        assert_eq!(store.list_threads()?, vec![remote.clone()]);

        let mut forged = thread_owned_by(&me)?;
        forged.id = remote.id.clone();
        forged.title = "overwritten".to_owned();
        assert!(!store.apply_remote(&forged)?);
        assert_eq!(store.list_threads()?, vec![remote]);
        Ok(())
    }

    #[test]
    fn tombstone_from_another_device_hides_the_thread() -> TestResult {
        let store = memory_store()?;
        let other = DeviceId::parse(&"e".repeat(32))?;
        let mut thread = thread_owned_by(&other)?;
        store.apply_remote(&thread)?;
        thread.deleted = true;
        store.apply_remote(&thread)?;
        assert!(store.list_threads()?.is_empty());
        Ok(())
    }

    #[test]
    fn pull_cursor_starts_at_zero_and_persists() -> TestResult {
        let store = memory_store()?;
        assert_eq!(store.pull_cursor()?, 0);
        store.set_pull_cursor(42)?;
        assert_eq!(store.pull_cursor()?, 42);
        Ok(())
    }
}
