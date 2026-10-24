//! Wire format for pushes and pulls between devices and the leader.
//!
//! A sequenced line is a device or leader sequence number followed by a thread
//! record. An ack line is `ok`, the last sequence processed, and the number of
//! rejected changes.
use any_core::Thread;

use crate::thread::{thread_from_record, thread_record};
use crate::{ProtocolError, decode_record, encode_record};

/// Encodes a sequence number and a thread as one line.
#[must_use]
pub fn sequenced_line(seq: i64, thread: &Thread) -> String {
    format!("{seq}\t{}", thread_record(thread))
}

/// Decodes a line produced by [`sequenced_line`].
///
/// # Errors
///
/// Returns an error if the sequence number or the thread record is malformed.
pub fn parse_sequenced_line(line: &str) -> Result<(i64, Thread), ProtocolError> {
    let (seq, record) = line
        .split_once('\t')
        .ok_or_else(|| ProtocolError::Malformed("missing sequence number".to_owned()))?;
    let seq = seq
        .parse()
        .map_err(|_| ProtocolError::Malformed(format!("bad sequence number `{seq}`")))?;
    Ok((seq, thread_from_record(record)?))
}

/// Encodes the leader's answer to a push.
#[must_use]
pub fn ack_line(last_seq: i64, rejected: usize) -> String {
    encode_record(&["ok", &last_seq.to_string(), &rejected.to_string()])
}

/// Decodes the leader's answer to a push. Returns the last sequence and the rejected count.
///
/// # Errors
///
/// Returns an error if the answer is not an ack line.
pub fn parse_ack(line: &str) -> Result<(i64, usize), ProtocolError> {
    match decode_record(line)?.as_slice() {
        [ok, last, rejected] if ok == "ok" => {
            let last = last
                .parse()
                .map_err(|_| ProtocolError::Malformed(format!("bad ack sequence `{last}`")))?;
            let rejected = rejected
                .parse()
                .map_err(|_| ProtocolError::Malformed(format!("bad ack count `{rejected}`")))?;
            Ok((last, rejected))
        }
        _ => Err(ProtocolError::Malformed(format!("not an ack: `{line}`"))),
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};

    use super::{ack_line, parse_ack, parse_sequenced_line, sequenced_line};

    #[test]
    fn sequenced_line_roundtrips() -> Result<(), Box<dyn Error>> {
        let thread = Thread {
            id: ThreadId::parse(&"a".repeat(32))?,
            repo: "/srv/app".to_owned(),
            title: "x\ty".to_owned(),
            clone_path: "/c".to_owned(),
            status: ThreadStatus::Ready,
            owner: DeviceId::parse(&"b".repeat(32))?,
            deleted: false,
        };
        let (seq, parsed) = parse_sequenced_line(&sequenced_line(7, &thread))?;
        assert_eq!(seq, 7);
        assert_eq!(parsed, thread);
        Ok(())
    }

    #[test]
    fn ack_roundtrips() -> Result<(), Box<dyn Error>> {
        assert_eq!(parse_ack(&ack_line(12, 2))?, (12, 2));
        assert!(parse_ack("nope").is_err());
        Ok(())
    }
}
