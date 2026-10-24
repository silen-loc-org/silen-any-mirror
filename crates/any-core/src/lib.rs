//! Domain types shared by the store, the service, and the TUI.
#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::{self, Read};

pub mod digest;

pub use digest::{sha256, sha256_hex};

const ID_BYTES: usize = 16;
const ID_HEX_LEN: usize = ID_BYTES * 2;
/// Bytes of randomness in a device key.
pub const KEY_BYTES: usize = 32;

/// Returned when text is not a valid identifier or status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

macro_rules! hex_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// Creates a random id from `/dev/urandom`.
            ///
            /// # Errors
            ///
            /// Returns an error if the random source cannot be read.
            pub fn generate() -> io::Result<Self> {
                random_hex(ID_BYTES).map(Self)
            }

            /// Parses an id from its text form.
            ///
            /// # Errors
            ///
            /// Returns an error unless `text` is 32 lowercase hex characters.
            pub fn parse(text: &str) -> Result<Self, ParseError> {
                validate_hex(text).map(|()| Self(text.to_owned()))
            }

            /// Returns the id as text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

hex_id!(
    /// Identifies one thread: one agent conversation plus its fresh clone.
    ThreadId
);

hex_id!(
    /// Identifies one device running `any`. Each thread is owned by the device that created it.
    DeviceId
);

/// Where a thread is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadStatus {
    /// The clone is being made. The thread cannot be used or deleted yet.
    Cloning,
    /// The clone exists and the thread can be used.
    Ready,
    /// Creating the clone failed. The thread stays visible so it can be retried or deleted.
    Failed,
}

impl ThreadStatus {
    /// Returns the stored text form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cloning => "cloning",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    /// Parses the stored text form.
    ///
    /// # Errors
    ///
    /// Returns an error for any text other than `cloning`, `ready`, or `failed`.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        match text {
            "cloning" => Ok(Self::Cloning),
            "ready" => Ok(Self::Ready),
            "failed" => Ok(Self::Failed),
            other => Err(ParseError::new(format!("unknown thread status `{other}`"))),
        }
    }
}

/// One thread: a conversation plus a fresh clone of its repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    /// Stable identifier.
    pub id: ThreadId,
    /// Repository the clone came from (URL or local path).
    pub repo: String,
    /// Human-readable title.
    pub title: String,
    /// Directory of the clone on the owner device.
    pub clone_path: String,
    /// Creation status.
    pub status: ThreadStatus,
    /// Device that owns the thread. Only the owner writes its clone.
    pub owner: DeviceId,
    /// Tombstone flag. Deleted threads are kept so the deletion can sync.
    pub deleted: bool,
}

/// Returns the last path segment of a repository URL or path. Used as the default thread title.
#[must_use]
pub fn default_title(repo: &str) -> String {
    repo.trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or("thread")
        .to_owned()
}

/// Returns `len` random bytes from `/dev/urandom`, as 2 × `len` lowercase hex characters.
///
/// # Errors
///
/// Returns an error if the random source cannot be read.
pub fn random_hex(len: usize) -> io::Result<String> {
    let mut bytes = vec![0_u8; len];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut hex = String::with_capacity(len * 2);
    for byte in bytes {
        write!(hex, "{byte:02x}").ok();
    }
    Ok(hex)
}

/// Returns a new random device key: [`KEY_BYTES`] random bytes as hex.
///
/// # Errors
///
/// Returns an error if the random source cannot be read.
pub fn generate_key() -> io::Result<String> {
    random_hex(KEY_BYTES)
}

/// Returns true if `text` is a device key: 64 lowercase hex characters.
#[must_use]
pub fn is_key(text: &str) -> bool {
    text.len() == KEY_BYTES * 2
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_hex(text: &str) -> Result<(), ParseError> {
    let valid = text.len() == ID_HEX_LEN
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if valid {
        Ok(())
    } else {
        Err(ParseError::new(format!("invalid id `{text}`")))
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceId, ParseError, ThreadId, ThreadStatus, default_title};

    #[test]
    fn default_title_is_the_last_repo_segment() {
        assert_eq!(
            default_title("https://host/team/web-app.git"),
            "web-app.git"
        );
        assert_eq!(default_title("/srv/repos/api/"), "api");
        assert_eq!(default_title(""), "thread");
    }

    #[test]
    fn generated_ids_are_valid_and_distinct() -> Result<(), ParseError> {
        let a = ThreadId::generate().map_err(|e| ParseError::new(e.to_string()))?;
        let b = ThreadId::generate().map_err(|e| ParseError::new(e.to_string()))?;
        assert_eq!(ThreadId::parse(a.as_str())?, a);
        assert_ne!(a, b);
        Ok(())
    }

    #[test]
    fn parse_rejects_wrong_length_and_uppercase() {
        assert!(DeviceId::parse("abc").is_err());
        assert!(DeviceId::parse(&"A".repeat(32)).is_err());
        assert!(DeviceId::parse(&"a".repeat(32)).is_ok());
    }

    #[test]
    fn status_roundtrips_through_text() -> Result<(), ParseError> {
        for status in [
            ThreadStatus::Cloning,
            ThreadStatus::Ready,
            ThreadStatus::Failed,
        ] {
            assert_eq!(ThreadStatus::parse(status.as_str())?, status);
        }
        assert!(ThreadStatus::parse("nope").is_err());
        Ok(())
    }
}
