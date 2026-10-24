//! Minimal HTTPS request helper built on [`crate::TlsStream`].
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};

use crate::TlsStream;

/// Sends one HTTP/1.1 POST request over TLS and returns the response body.
///
/// # Errors
///
/// Returns an error if the connection, TLS handshake, or I/O fails, or the response is malformed.
pub fn post(
    host: &str,
    path: &str,
    body: &str,
    headers: &[(&str, &str)],
) -> Result<String, std::io::Error> {
    let mut stream = TlsStream::connect(host, 443)?;
    let mut req = String::new();
    let _ = write!(
        req,
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        let _ = writeln!(req, "{k}: {v}");
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
    }
    let mut body = String::new();
    reader.read_to_string(&mut body)?;
    Ok(body)
}
