//! Wire form of a thread: one record line with the thread's seven fields.
use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};

use crate::{ProtocolError, decode_record, encode_record};

/// Encodes a thread as one record line.
#[must_use]
pub fn thread_record(thread: &Thread) -> String {
    encode_record(&[
        thread.id.as_str(),
        &thread.repo,
        &thread.title,
        &thread.clone_path,
        thread.status.as_str(),
        thread.owner.as_str(),
        if thread.deleted { "1" } else { "0" },
    ])
}

/// Decodes a thread from one record line produced by [`thread_record`].
///
/// # Errors
///
/// Returns an error if the line has the wrong number of fields or a field does not parse.
pub fn thread_from_record(line: &str) -> Result<Thread, ProtocolError> {
    match decode_record(line)?.as_slice() {
        [id, repo, title, clone_path, status, owner, deleted] => Ok(Thread {
            id: ThreadId::parse(id).map_err(|err| ProtocolError::Malformed(err.to_string()))?,
            repo: repo.clone(),
            title: title.clone(),
            clone_path: clone_path.clone(),
            status: ThreadStatus::parse(status)
                .map_err(|err| ProtocolError::Malformed(err.to_string()))?,
            owner: DeviceId::parse(owner)
                .map_err(|err| ProtocolError::Malformed(err.to_string()))?,
            deleted: deleted == "1",
        }),
        fields => Err(ProtocolError::Malformed(format!(
            "thread record has {} fields, expected 7",
            fields.len()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};

    use super::{thread_from_record, thread_record};

    #[test]
    fn thread_roundtrips_through_record() -> Result<(), Box<dyn Error>> {
        let thread = Thread {
            id: ThreadId::parse(&"a".repeat(32))?,
            repo: "/srv/app".to_owned(),
            title: "fix\ttabs".to_owned(),
            clone_path: "/home/me/clones/a".to_owned(),
            status: ThreadStatus::Failed,
            owner: DeviceId::parse(&"b".repeat(32))?,
            deleted: true,
        };
        assert_eq!(thread_from_record(&thread_record(&thread))?, thread);
        Ok(())
    }

    #[test]
    fn wrong_field_count_is_rejected() {
        assert!(thread_from_record("only\tthree\tfields").is_err());
    }
}
