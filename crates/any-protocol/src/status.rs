//! The status report the service gives its clients: the leader, the last sync, and known devices.
//!
//! One record per line, in the [`encode_record`] format. Unknown lines are an error.
use crate::{ProtocolError, decode_record, encode_record};

/// What the service knows about the leader and the devices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Leader URL, if one is configured.
    pub leader: Option<String>,
    /// Unix time, in seconds, of the last sync that succeeded.
    pub last_sync_ok: Option<i64>,
    /// Message from the last sync that failed, if the most recent sync failed.
    pub last_sync_error: Option<String>,
    /// The id of the device answering.
    pub this_device: Option<String>,
    /// Id, name, and unix time last seen, for every device the leader has told this device about.
    pub devices: Vec<(String, String, i64)>,
}

impl Status {
    /// Encodes the status, one record per line.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut lines = Vec::new();
        if let Some(leader) = &self.leader {
            lines.push(encode_record(&["leader", leader.as_str()]));
        }
        if let Some(at) = self.last_sync_ok {
            lines.push(encode_record(&["last_sync_ok", &at.to_string()]));
        }
        if let Some(error) = &self.last_sync_error {
            lines.push(encode_record(&["last_sync_error", error.as_str()]));
        }
        if let Some(id) = &self.this_device {
            lines.push(encode_record(&["this_device", id.as_str()]));
        }
        for (id, name, seen) in &self.devices {
            lines.push(encode_record(&[
                "device",
                id.as_str(),
                name.as_str(),
                &seen.to_string(),
            ]));
        }
        lines.join("\n")
    }

    /// Decodes a status produced by [`Status::to_text`].
    ///
    /// # Errors
    ///
    /// Returns an error if a line is not a known record or a number does not parse.
    pub fn parse(text: &str) -> Result<Self, ProtocolError> {
        let mut status = Self::default();
        for line in text.lines().filter(|line| !line.is_empty()) {
            match decode_record(line)?.as_slice() {
                [key, value] if key == "leader" => status.leader = Some(value.clone()),
                [key, value] if key == "last_sync_ok" => {
                    let at = value.parse().map_err(|_| {
                        ProtocolError::Malformed(format!("bad sync time `{value}`"))
                    })?;
                    status.last_sync_ok = Some(at);
                }
                [key, value] if key == "last_sync_error" => {
                    status.last_sync_error = Some(value.clone());
                }
                [key, value] if key == "this_device" => status.this_device = Some(value.clone()),
                [key, id, name, seen] if key == "device" => {
                    let seen = seen
                        .parse()
                        .map_err(|_| ProtocolError::Malformed(format!("bad time `{seen}`")))?;
                    status.devices.push((id.clone(), name.clone(), seen));
                }
                _ => {
                    return Err(ProtocolError::Malformed(format!(
                        "bad status line `{line}`"
                    )));
                }
            }
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::Status;

    #[test]
    fn status_round_trips_with_tricky_text() -> Result<(), Box<dyn Error>> {
        let status = Status {
            leader: Some("http://vps:7447".to_owned()),
            last_sync_ok: Some(1_700_000_000),
            last_sync_error: Some("refused\nby\tleader".to_owned()),
            this_device: Some("b".repeat(32)),
            devices: vec![("a".repeat(32), "laptop\tone".to_owned(), 42)],
        };
        assert_eq!(Status::parse(&status.to_text())?, status);
        assert_eq!(Status::parse("")?, Status::default());
        Ok(())
    }

    #[test]
    fn unknown_line_is_rejected() {
        assert!(Status::parse("mystery\tvalue").is_err());
    }
}
