//! The only crate that talks to `SQLite`'s C API.
//!
//! `SQLite` is vendored from its public-domain amalgamation and compiled by
//! `build.rs`. Everything here is wrapped in a small safe API so the rest of
//! the workspace never touches a raw pointer.
#![deny(unsafe_op_in_unsafe_fn)]

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::slice;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_INTEGER: c_int = 1;
const SQLITE_TEXT: c_int = 3;
const SQLITE_NULL: c_int = 5;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_NOMUTEX: c_int = 0x0000_8000;
const BUSY_TIMEOUT_MS: c_int = 5_000;
const LOCAL_ERROR_CODE: c_int = -1;

enum Sqlite3 {}
enum Statement {}

unsafe extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        db: *mut *mut Sqlite3,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close_v2(db: *mut Sqlite3) -> c_int;
    fn sqlite3_errmsg(db: *mut Sqlite3) -> *const c_char;
    fn sqlite3_busy_timeout(db: *mut Sqlite3, ms: c_int) -> c_int;
    fn sqlite3_changes64(db: *mut Sqlite3) -> i64;
    fn sqlite3_prepare_v2(
        db: *mut Sqlite3,
        sql: *const c_char,
        n_byte: c_int,
        stmt: *mut *mut Statement,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_finalize(stmt: *mut Statement) -> c_int;
    fn sqlite3_step(stmt: *mut Statement) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut Statement, index: c_int, value: i64) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut Statement,
        index: c_int,
        text: *const c_char,
        n_bytes: c_int,
        destructor: *const c_void,
    ) -> c_int;
    fn sqlite3_bind_null(stmt: *mut Statement, index: c_int) -> c_int;
    fn sqlite3_column_count(stmt: *mut Statement) -> c_int;
    fn sqlite3_column_type(stmt: *mut Statement, column: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut Statement, column: c_int) -> i64;
    fn sqlite3_column_text(stmt: *mut Statement, column: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: *mut Statement, column: c_int) -> c_int;
}

/// A `SQLite` connection. It can move between threads but is never shared.
pub struct Connection {
    db: *mut Sqlite3,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: The handle is opened with SQLITE_OPEN_NOMUTEX and the type is !Sync,
// so it is used by one thread at a time. SQLite connections are not tied to
// the thread that opened them, so moving one between threads is sound.
unsafe impl Send for Connection {}

impl Connection {
    /// Opens or creates the database at `path`. Use `:memory:` for an in-memory database.
    ///
    /// # Errors
    ///
    /// Returns an error if the path contains a NUL byte or `SQLite` cannot open it.
    pub fn open(path: &Path) -> Result<Self, SqlError> {
        let c_path = to_cstring(path.as_os_str().as_bytes())?;
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NOMUTEX;
        let mut db = ptr::null_mut();
        // SAFETY: `c_path` is NUL-terminated and alive for the call, and `db` is
        // a valid out-pointer.
        let code = unsafe { sqlite3_open_v2(c_path.as_ptr(), &raw mut db, flags, ptr::null()) };
        let connection = Self {
            db,
            _not_sync: PhantomData,
        };
        if code != SQLITE_OK {
            return Err(connection.error(code));
        }
        // SAFETY: `connection.db` is a live handle from a successful open.
        unsafe { sqlite3_busy_timeout(connection.db, BUSY_TIMEOUT_MS) };
        Ok(connection)
    }

    /// Runs one or more statements that return no rows.
    ///
    /// # Errors
    ///
    /// Returns the first `SQLite` error encountered.
    pub fn execute_batch(&self, sql: &str) -> Result<(), SqlError> {
        let c_sql = to_cstring(sql.as_bytes())?;
        let mut rest = c_sql.as_ptr();
        loop {
            // SAFETY: `rest` always points inside `c_sql`, which is alive and
            // NUL-terminated for the whole loop.
            if unsafe { *rest } == 0 {
                return Ok(());
            }
            let mut stmt = ptr::null_mut();
            let mut next = ptr::null();
            // SAFETY: `self.db` is live, `rest` is a valid C string, and both
            // out-pointers are valid.
            let code =
                unsafe { sqlite3_prepare_v2(self.db, rest, -1, &raw mut stmt, &raw mut next) };
            if code != SQLITE_OK {
                return Err(self.error(code));
            }
            if !stmt.is_null() {
                let statement = PreparedStatement {
                    ptr: stmt,
                    conn: self,
                };
                while statement.step()? {}
            }
            rest = next;
        }
    }

    /// Runs one statement that returns no rows and reports how many rows changed.
    ///
    /// # Errors
    ///
    /// Returns an error if the SQL is invalid, a parameter cannot be bound, or execution fails.
    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<i64, SqlError> {
        let statement = self.prepare(sql)?;
        statement.bind(params)?;
        while statement.step()? {}
        Ok(self.changes())
    }

    /// Runs one statement and collects every row.
    ///
    /// # Errors
    ///
    /// Returns an error if the SQL is invalid, a parameter cannot be bound, or a value cannot be read.
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Vec<Row>, SqlError> {
        let statement = self.prepare(sql)?;
        statement.bind(params)?;
        let mut rows = Vec::new();
        while statement.step()? {
            rows.push(statement.row()?);
        }
        Ok(rows)
    }

    /// Runs `body` inside `BEGIN IMMEDIATE` and `COMMIT`. Any error rolls back.
    ///
    /// # Errors
    ///
    /// Returns the error from `body`, or from `BEGIN` or `COMMIT`.
    pub fn transaction<T>(
        &self,
        body: impl FnOnce(&Self) -> Result<T, SqlError>,
    ) -> Result<T, SqlError> {
        self.execute_batch("BEGIN IMMEDIATE")?;
        match body(self) {
            Ok(value) => {
                self.execute_batch("COMMIT").inspect_err(|_| {
                    self.execute_batch("ROLLBACK").ok();
                })?;
                Ok(value)
            }
            Err(err) => {
                self.execute_batch("ROLLBACK").ok();
                Err(err)
            }
        }
    }

    fn prepare(&self, sql: &str) -> Result<PreparedStatement<'_>, SqlError> {
        let c_sql = to_cstring(sql.as_bytes())?;
        let mut stmt = ptr::null_mut();
        // SAFETY: `self.db` is live, `c_sql` is NUL-terminated, and `stmt` is a
        // valid out-pointer. The tail pointer is allowed to be null.
        let code = unsafe {
            sqlite3_prepare_v2(self.db, c_sql.as_ptr(), -1, &raw mut stmt, ptr::null_mut())
        };
        if code != SQLITE_OK {
            return Err(self.error(code));
        }
        if stmt.is_null() {
            return Err(SqlError::local("statement is empty"));
        }
        Ok(PreparedStatement {
            ptr: stmt,
            conn: self,
        })
    }

    fn changes(&self) -> i64 {
        // SAFETY: `self.db` is a live handle.
        unsafe { sqlite3_changes64(self.db) }
    }

    fn error(&self, code: c_int) -> SqlError {
        let message = if self.db.is_null() {
            "out of memory".to_owned()
        } else {
            // SAFETY: `self.db` is live, and the message is copied before any
            // further call on this connection.
            unsafe { CStr::from_ptr(sqlite3_errmsg(self.db)) }
                .to_string_lossy()
                .into_owned()
        };
        SqlError { code, message }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.db.is_null() {
            // SAFETY: the handle came from `sqlite3_open_v2` and is closed only here.
            unsafe { sqlite3_close_v2(self.db) };
        }
    }
}

struct PreparedStatement<'conn> {
    ptr: *mut Statement,
    conn: &'conn Connection,
}

impl PreparedStatement<'_> {
    fn bind(&self, params: &[Value]) -> Result<(), SqlError> {
        for (position, value) in params.iter().enumerate() {
            let index = c_int::try_from(position + 1)
                .map_err(|_| SqlError::local("too many parameters"))?;
            let code = match value {
                // SAFETY: `self.ptr` is a live prepared statement and `index`
                // is in range for the statement's parameters.
                Value::Null => unsafe { sqlite3_bind_null(self.ptr, index) },
                // SAFETY: as above.
                Value::Int(number) => unsafe { sqlite3_bind_int64(self.ptr, index, *number) },
                Value::Text(text) => {
                    let len = c_int::try_from(text.len())
                        .map_err(|_| SqlError::local("text parameter is too long"))?;
                    // SAFETY: SQLITE_TRANSIENT (-1) makes SQLite copy the bytes
                    // before returning, so `text` only needs to live for the call.
                    unsafe {
                        sqlite3_bind_text(self.ptr, index, text.as_ptr().cast(), len, transient())
                    }
                }
            };
            if code != SQLITE_OK {
                return Err(self.conn.error(code));
            }
        }
        Ok(())
    }

    fn step(&self) -> Result<bool, SqlError> {
        // SAFETY: `self.ptr` is a live prepared statement.
        match unsafe { sqlite3_step(self.ptr) } {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            code => Err(self.conn.error(code)),
        }
    }

    fn row(&self) -> Result<Row, SqlError> {
        // SAFETY: `self.ptr` is a live prepared statement positioned on a row.
        let count = unsafe { sqlite3_column_count(self.ptr) };
        let mut values = Vec::new();
        for column in 0..count {
            // SAFETY: `column` is within the statement's column count.
            let kind = unsafe { sqlite3_column_type(self.ptr, column) };
            let value = match kind {
                // SAFETY: as above.
                SQLITE_INTEGER => Value::Int(unsafe { sqlite3_column_int64(self.ptr, column) }),
                SQLITE_TEXT => Value::Text(self.text(column)?),
                SQLITE_NULL => Value::Null,
                _ => return Err(SqlError::local("unsupported column type (float or blob)")),
            };
            values.push(value);
        }
        Ok(Row { values })
    }

    fn text(&self, column: c_int) -> Result<String, SqlError> {
        // SAFETY: `self.ptr` is live and positioned on a row. The pointer and
        // length are read in the order SQLite requires.
        let (ptr, len) = unsafe {
            let ptr = sqlite3_column_text(self.ptr, column);
            (ptr, sqlite3_column_bytes(self.ptr, column))
        };
        if ptr.is_null() {
            return Ok(String::new());
        }
        let len = usize::try_from(len).map_err(|_| SqlError::local("negative text length"))?;
        // SAFETY: SQLite keeps `len` bytes at `ptr` valid until the next step or reset,
        // and we copy them out here.
        let bytes = unsafe { slice::from_raw_parts(ptr, len) };
        String::from_utf8(bytes.to_vec()).map_err(|_| SqlError::local("text is not valid UTF-8"))
    }
}

impl Drop for PreparedStatement<'_> {
    fn drop(&mut self) {
        // SAFETY: the statement came from `sqlite3_prepare_v2` and is finalized only here.
        unsafe { sqlite3_finalize(self.ptr) };
    }
}

const fn transient() -> *const c_void {
    ptr::without_provenance::<c_void>(usize::MAX)
}

fn to_cstring(bytes: &[u8]) -> Result<CString, SqlError> {
    CString::new(bytes).map_err(|_| SqlError::local("input contains a NUL byte"))
}

/// A bound `SQLite` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// SQL NULL.
    Null,
    /// A 64-bit integer.
    Int(i64),
    /// UTF-8 text.
    Text(String),
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<i64> for Value {
    fn from(number: i64) -> Self {
        Self::Int(number)
    }
}

/// One result row, with columns in query order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    values: Vec<Value>,
}

impl Row {
    /// Returns the text value of column `index`.
    ///
    /// # Errors
    ///
    /// Returns an error if the column is missing or not text.
    pub fn text(&self, index: usize) -> Result<String, SqlError> {
        match self.values.get(index) {
            Some(Value::Text(text)) => Ok(text.clone()),
            _ => Err(SqlError::local(format!("column {index} is not text"))),
        }
    }

    /// Returns the integer value of column `index`.
    ///
    /// # Errors
    ///
    /// Returns an error if the column is missing or not an integer.
    pub fn int(&self, index: usize) -> Result<i64, SqlError> {
        match self.values.get(index) {
            Some(Value::Int(number)) => Ok(*number),
            _ => Err(SqlError::local(format!("column {index} is not an integer"))),
        }
    }
}

/// An error from `SQLite`, or from this wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlError {
    code: c_int,
    message: String,
}

impl SqlError {
    fn local(message: impl Into<String>) -> Self {
        Self {
            code: LOCAL_ERROR_CODE,
            message: message.into(),
        }
    }

    /// Returns the `SQLite` result code, or -1 for errors raised by this wrapper.
    #[must_use]
    pub const fn code(&self) -> c_int {
        self.code
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sqlite error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for SqlError {}

#[cfg(test)]
mod tests {
    use super::{Connection, SqlError, Value};
    use std::error::Error;
    use std::path::Path;

    type TestResult = Result<(), Box<dyn Error>>;

    fn memory() -> Result<Connection, SqlError> {
        Connection::open(Path::new(":memory:"))
    }

    #[test]
    fn open_and_query_roundtrip() -> TestResult {
        let conn = memory()?;
        conn.execute_batch("CREATE TABLE people (name TEXT, age INTEGER);")?;
        conn.execute(
            "INSERT INTO people (name, age) VALUES (?1, ?2)",
            &["ada".into(), 36_i64.into()],
        )?;
        conn.execute(
            "INSERT INTO people (name, age) VALUES (?1, ?2)",
            &["bob".into(), 7_i64.into()],
        )?;
        let rows = conn.query("SELECT name, age FROM people ORDER BY age", &[])?;
        let names: Vec<String> = rows
            .iter()
            .map(|row| row.text(0))
            .collect::<Result<_, _>>()?;
        assert_eq!(names, ["bob", "ada"]);
        let first = rows.first().ok_or("no rows")?;
        assert_eq!(first.int(1)?, 7);
        Ok(())
    }

    #[test]
    fn null_parameter_reads_back_as_null() -> TestResult {
        let conn = memory()?;
        conn.execute_batch("CREATE TABLE t (v TEXT);")?;
        conn.execute("INSERT INTO t (v) VALUES (?1)", &[Value::Null])?;
        let rows = conn.query("SELECT v FROM t", &[])?;
        let row = rows.first().ok_or("no rows")?;
        assert!(row.text(0).is_err(), "NULL must not read as text");
        Ok(())
    }

    #[test]
    fn execute_reports_changed_rows() -> TestResult {
        let conn = memory()?;
        conn.execute_batch("CREATE TABLE t (v INTEGER);")?;
        let changed = conn.execute("INSERT INTO t (v) VALUES (1), (2), (3)", &[])?;
        assert_eq!(changed, 3);
        Ok(())
    }

    #[test]
    fn transaction_rolls_back_on_error() -> TestResult {
        let conn = memory()?;
        conn.execute_batch("CREATE TABLE t (v INTEGER);")?;
        let result: Result<(), SqlError> = conn.transaction(|tx| {
            tx.execute("INSERT INTO t (v) VALUES (1)", &[])?;
            Err(SqlError::local("boom"))
        });
        assert!(result.is_err());
        let rows = conn.query("SELECT COUNT(*) FROM t", &[])?;
        let count = rows.first().ok_or("no rows")?.int(0)?;
        assert_eq!(count, 0);
        Ok(())
    }

    #[test]
    fn invalid_sql_reports_sqlite_error() -> TestResult {
        let conn = memory()?;
        let err = conn
            .execute("NOT SQL", &[])
            .err()
            .ok_or("expected an error")?;
        assert_ne!(err.code(), 0);
        Ok(())
    }
}
