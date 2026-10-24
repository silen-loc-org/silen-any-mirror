use std::fmt;
use std::io;

use any_core::ParseError;
use any_sqlite::SqlError;

/// Errors from the storage layer.
#[derive(Debug)]
pub enum StoreError {
    /// `SQLite` rejected a statement or failed to run it.
    Sql(SqlError),
    /// A stored value did not parse as a domain type.
    Parse(ParseError),
    /// Generating an identifier failed.
    Io(io::Error),
    /// The operation is not allowed in the current state. The message says why.
    Refused(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sql(err) => write!(f, "{err}"),
            Self::Parse(err) => write!(f, "stored value is invalid: {err}"),
            Self::Io(err) => write!(f, "{err}"),
            Self::Refused(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<SqlError> for StoreError {
    fn from(err: SqlError) -> Self {
        Self::Sql(err)
    }
}

impl From<ParseError> for StoreError {
    fn from(err: ParseError) -> Self {
        Self::Parse(err)
    }
}

impl From<io::Error> for StoreError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
