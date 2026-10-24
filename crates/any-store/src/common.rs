//! Helpers shared by the device and leader stores: migrations and thread rows.
use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};
use any_sqlite::{Connection, Row, SqlError, Value};

use crate::error::StoreError;

/// Column list for reading a thread row, in the order [`thread_from_row`] expects.
pub const THREAD_COLUMNS: &str = "id, repo, title, clone_path, status, owner, deleted";

/// Inserts or replaces a thread row, keyed by id.
pub const UPSERT_THREAD: &str =
    "INSERT INTO threads (id, repo, title, clone_path, status, owner, deleted)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(id) DO UPDATE SET
        repo = excluded.repo,
        title = excluded.title,
        clone_path = excluded.clone_path,
        status = excluded.status,
        owner = excluded.owner,
        deleted = excluded.deleted";

/// Runs `ddl` once, when the database is still at version 0. Sets the version to 1.
///
/// # Errors
///
/// Returns an error if the version cannot be read or the schema fails to apply.
pub fn migrate(conn: &Connection, ddl: &str) -> Result<(), StoreError> {
    let rows = conn.query("PRAGMA user_version", &[])?;
    let version = match rows.first() {
        Some(row) => row.int(0)?,
        None => 0,
    };
    if version == 0 {
        conn.transaction(|tx| -> Result<(), SqlError> {
            tx.execute_batch(ddl)?;
            tx.execute_batch("PRAGMA user_version = 1")
        })?;
    }
    Ok(())
}

/// Applies each step in `steps` that is newer than the database's version, in order.
/// Each step runs in its own transaction, and the version is set to the step's number.
///
/// # Errors
///
/// Returns an error if the version cannot be read or a step fails to apply.
pub fn migrate_steps(conn: &Connection, steps: &[&str]) -> Result<(), StoreError> {
    let rows = conn.query("PRAGMA user_version", &[])?;
    let version = match rows.first() {
        Some(row) => row.int(0)?,
        None => 0,
    };
    for (number, ddl) in steps.iter().enumerate() {
        let number = i64::try_from(number + 1).unwrap_or(i64::MAX);
        if number <= version {
            continue;
        }
        conn.transaction(|tx| -> Result<(), SqlError> {
            tx.execute_batch(ddl)?;
            tx.execute_batch(&format!("PRAGMA user_version = {number}"))
        })?;
    }
    Ok(())
}

/// Values for [`UPSERT_THREAD`] and for the change tables, in column order.
#[must_use]
pub fn thread_values(thread: &Thread) -> Vec<Value> {
    vec![
        thread.id.as_str().into(),
        thread.repo.as_str().into(),
        thread.title.as_str().into(),
        thread.clone_path.as_str().into(),
        thread.status.as_str().into(),
        thread.owner.as_str().into(),
        i64::from(thread.deleted).into(),
    ]
}

/// Reads a thread from a row whose first seven columns follow [`THREAD_COLUMNS`].
///
/// # Errors
///
/// Returns an error if a column is missing or does not parse.
pub fn thread_from_row(row: &Row, offset: usize) -> Result<Thread, StoreError> {
    let at = |column: usize| column + offset;
    Ok(Thread {
        id: ThreadId::parse(&row.text(at(0))?)?,
        repo: row.text(at(1))?,
        title: row.text(at(2))?,
        clone_path: row.text(at(3))?,
        status: ThreadStatus::parse(&row.text(at(4))?)?,
        owner: DeviceId::parse(&row.text(at(5))?)?,
        deleted: row.int(at(6))? != 0,
    })
}
