#![forbid(unsafe_code)]
//! Minimal HTTP/1.1 framing for the local socket and the leader.
//!
//! One request per connection, always with `Content-Length`. No chunked
//! encoding, no keep-alive, no TLS. Limits keep a bad peer from using
//! unbounded memory.
use std::fmt;
use std::io::{self, BufRead, Read, Write};

pub mod status;
pub mod sync;
pub mod thread;

/// Largest allowed header section, in bytes.
pub const MAX_HEADER_BYTES: u64 = 16 * 1024;
/// Largest allowed body, in bytes.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Errors from reading or writing HTTP messages.
#[derive(Debug)]
pub enum ProtocolError {
    /// The socket or stream failed.
    Io(io::Error),
    /// The bytes are not a valid HTTP message.
    Malformed(String),
    /// The message exceeds a size limit.
    TooLarge,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Malformed(reason) => write!(f, "malformed message: {reason}"),
            Self::TooLarge => f.write_str("message is too large"),
        }
    }
}

impl std::error::Error for ProtocolError {}

impl From<io::Error> for ProtocolError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// The request methods this protocol uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Read.
    Get,
    /// Create or act.
    Post,
    /// Remove.
    Delete,
}

impl Method {
    /// Returns the method as sent on the request line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Delete => "DELETE",
        }
    }

    fn parse(text: &str) -> Result<Self, ProtocolError> {
        match text {
            "GET" => Ok(Self::Get),
            "POST" => Ok(Self::Post),
            "DELETE" => Ok(Self::Delete),
            other => Err(ProtocolError::Malformed(format!(
                "unsupported method `{other}`"
            ))),
        }
    }
}

/// A parsed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Method.
    pub method: Method,
    /// Request target, such as `/v1/threads`.
    pub path: String,
    /// Headers. Names are lowercase.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
}

impl Request {
    /// Builds a request with no headers.
    #[must_use]
    pub fn new(method: Method, path: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            method,
            path: path.into(),
            headers: Vec::new(),
            body,
        }
    }

    /// Adds a header. The name is stored in lowercase.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_ascii_lowercase(), value.into()));
        self
    }

    /// Returns the bearer token from the `Authorization` header, if any.
    #[must_use]
    pub fn bearer_token(&self) -> Option<&str> {
        self.header("authorization")?.strip_prefix("Bearer ")
    }

    /// Returns the value of the first header named `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == &name.to_ascii_lowercase())
            .map(|(_, value)| value.as_str())
    }
}

/// A response with a status code and a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// HTTP status code.
    pub status: u16,
    /// Body bytes.
    pub body: Vec<u8>,
}

impl Response {
    /// Builds a response.
    #[must_use]
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }

    /// Returns the body as lossy UTF-8 text.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Reads one request. Returns `None` if the peer closed the stream before sending anything.
///
/// # Errors
///
/// Returns an error for I/O failures, malformed requests, or messages over the size limits.
pub fn read_request(reader: &mut impl BufRead) -> Result<Option<Request>, ProtocolError> {
    let Some((mut request, length)) = read_head(reader)? else {
        return Ok(None);
    };
    request.body = read_body(reader, length)?;
    Ok(Some(request))
}

/// Reads the request line and headers only.
///
/// Returns the request with an empty body, and the body length the headers declare. The body is
/// still unread, so the caller can refuse the request before spending memory on it, then call
/// [`read_body`]. Returns `None` if the peer closed the stream before sending anything.
///
/// # Errors
///
/// Returns an error for I/O failures, malformed requests, or a head over the size limit.
pub fn read_head(reader: &mut impl BufRead) -> Result<Option<(Request, usize)>, ProtocolError> {
    let mut head = reader.by_ref().take(MAX_HEADER_BYTES);
    let mut line = String::new();
    if head.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let (method, path) = parse_request_line(line.trim_end())?;
    let headers = read_headers(&mut head)?;
    let length = content_length(&headers)?.unwrap_or(0);
    Ok(Some((
        Request {
            method,
            path,
            headers,
            body: Vec::new(),
        },
        length,
    )))
}

/// Reads exactly `length` body bytes after a head from [`read_head`].
///
/// # Errors
///
/// Returns an error if the stream fails or ends early.
pub fn read_body(reader: &mut impl BufRead, length: usize) -> Result<Vec<u8>, ProtocolError> {
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body)?;
    Ok(body)
}

/// Writes one request, with `Connection: close` and a `Content-Length`.
///
/// # Errors
///
/// Returns an error if the stream fails.
pub fn write_request(writer: &mut impl Write, request: &Request) -> io::Result<()> {
    write!(
        writer,
        "{} {} HTTP/1.1\r\nHost: any\r\nContent-Length: {}\r\nConnection: close\r\n",
        request.method.as_str(),
        request.path,
        request.body.len()
    )?;
    for (name, value) in &request.headers {
        write!(writer, "{name}: {value}\r\n")?;
    }
    writer.write_all(b"\r\n")?;
    writer.write_all(&request.body)?;
    writer.flush()
}

/// Writes one response, with `Connection: close` and a `Content-Length`.
///
/// # Errors
///
/// Returns an error if the stream fails.
pub fn write_response(writer: &mut impl Write, response: &Response) -> io::Result<()> {
    write!(
        writer,
        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        reason_phrase(response.status),
        response.body.len()
    )?;
    writer.write_all(&response.body)?;
    writer.flush()
}

/// Reads one response. A body without `Content-Length` is read to end of stream.
///
/// # Errors
///
/// Returns an error for I/O failures, malformed responses, or bodies over the size limit.
pub fn read_response(reader: &mut impl BufRead) -> Result<Response, ProtocolError> {
    let mut head = reader.by_ref().take(MAX_HEADER_BYTES);
    let mut line = String::new();
    if head.read_line(&mut line)? == 0 {
        return Err(ProtocolError::Malformed("empty response".to_owned()));
    }
    let status = parse_status_line(line.trim_end())?;
    let headers = read_headers(&mut head)?;
    let body = if let Some(length) = content_length(&headers)? {
        let mut body = vec![0_u8; length];
        reader.read_exact(&mut body)?;
        body
    } else {
        let mut body = Vec::new();
        reader
            .by_ref()
            .take(u64::try_from(MAX_BODY_BYTES).unwrap_or(u64::MAX) + 1)
            .read_to_end(&mut body)?;
        body
    };
    Ok(Response { status, body })
}

/// Reads a request from `stream`, calls `handler`, and writes the response.
///
/// # Errors
///
/// Returns an error if the request is malformed or the stream fails. A malformed
/// request gets a `400` response before the error is returned.
pub fn serve_once<S: Read + Write>(
    stream: &mut S,
    handler: impl FnOnce(&Request) -> Response,
) -> Result<(), ProtocolError> {
    let mut reader = io::BufReader::new(&mut *stream);
    let request = match read_request(&mut reader) {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(err) => {
            drop(reader);
            write_response(stream, &Response::new(400, err.to_string()))?;
            return Err(err);
        }
    };
    drop(reader);
    let response = handler(&request);
    write_response(stream, &response)?;
    Ok(())
}

/// Sends one request over `stream` and reads the response.
///
/// # Errors
///
/// Returns an error if the stream fails or the response is malformed.
pub fn round_trip<S: Read + Write>(
    stream: &mut S,
    request: &Request,
) -> Result<Response, ProtocolError> {
    write_request(stream, request)?;
    let mut reader = io::BufReader::new(stream);
    read_response(&mut reader)
}

/// Encodes fields as one line. Tabs separate fields. `\`, tab, CR, and LF inside a field are escaped.
#[must_use]
pub fn encode_record(fields: &[&str]) -> String {
    let mut line = String::new();
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            line.push('\t');
        }
        for ch in field.chars() {
            match ch {
                '\\' => line.push_str("\\\\"),
                '\t' => line.push_str("\\t"),
                '\n' => line.push_str("\\n"),
                '\r' => line.push_str("\\r"),
                other => line.push(other),
            }
        }
    }
    line
}

/// Decodes one line produced by [`encode_record`].
///
/// # Errors
///
/// Returns an error for an unknown escape sequence or a dangling backslash.
pub fn decode_record(line: &str) -> Result<Vec<String>, ProtocolError> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        let current = fields
            .last_mut()
            .ok_or_else(|| ProtocolError::Malformed("empty field list".to_owned()))?;
        match ch {
            '\t' => fields.push(String::new()),
            '\\' => {
                let escaped = match chars.next() {
                    Some('\\') => '\\',
                    Some('t') => '\t',
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some(other) => {
                        return Err(ProtocolError::Malformed(format!(
                            "unknown escape `\\{other}`"
                        )));
                    }
                    None => {
                        return Err(ProtocolError::Malformed("dangling backslash".to_owned()));
                    }
                };
                current.push(escaped);
            }
            other => current.push(other),
        }
    }
    Ok(fields)
}

fn parse_request_line(line: &str) -> Result<(Method, String), ProtocolError> {
    let mut parts = line.split(' ');
    let (Some(method), Some(path), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ProtocolError::Malformed(format!(
            "bad request line `{line}`"
        )));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(ProtocolError::Malformed(format!(
            "unsupported version `{version}`"
        )));
    }
    Ok((Method::parse(method)?, path.to_owned()))
}

fn parse_status_line(line: &str) -> Result<u16, ProtocolError> {
    let mut parts = line.splitn(3, ' ');
    match (parts.next(), parts.next()) {
        (Some(version), Some(code)) if version.starts_with("HTTP/1.") => code
            .parse::<u16>()
            .map_err(|_| ProtocolError::Malformed(format!("bad status `{code}`"))),
        _ => Err(ProtocolError::Malformed(format!(
            "bad status line `{line}`"
        ))),
    }
}

fn read_headers(head: &mut impl BufRead) -> Result<Vec<(String, String)>, ProtocolError> {
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if head.read_line(&mut line)? == 0 {
            return Err(ProtocolError::Malformed(
                "headers ended before the blank line".to_owned(),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return Ok(headers);
        }
        let (name, value) = trimmed
            .split_once(':')
            .ok_or_else(|| ProtocolError::Malformed(format!("bad header `{trimmed}`")))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
}

fn content_length(headers: &[(String, String)]) -> Result<Option<usize>, ProtocolError> {
    let Some((_, value)) = headers.iter().find(|(name, _)| name == "content-length") else {
        return Ok(None);
    };
    let length: usize = value
        .parse()
        .map_err(|_| ProtocolError::Malformed(format!("bad content-length `{value}`")))?;
    if length > MAX_BODY_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    Ok(Some(length))
}

const fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io::{BufReader, Cursor};

    use super::{
        Method, ProtocolError, Request, Response, decode_record, encode_record, read_request,
        read_response, write_request, write_response,
    };

    type TestResult = Result<(), Box<dyn Error>>;

    #[test]
    fn record_roundtrip_with_tabs_newlines_and_backslashes() -> TestResult {
        let fields = ["a\tb", "line\nbreak", "back\\slash", "cr\r", ""];
        let line = encode_record(&fields);
        assert!(!line.contains('\n'), "encoded record must be one line");
        assert_eq!(decode_record(&line)?, fields);
        Ok(())
    }

    #[test]
    fn decode_rejects_unknown_escape() {
        assert!(decode_record("bad\\q").is_err());
        assert!(decode_record("dangling\\").is_err());
    }

    #[test]
    fn request_roundtrips_with_body_and_headers() -> TestResult {
        let request = Request::new(Method::Post, "/v1/threads", b"hello".to_vec())
            .with_header("Authorization", "Bearer secret");
        let mut wire = Vec::new();
        write_request(&mut wire, &request)?;

        let parsed =
            read_request(&mut BufReader::new(Cursor::new(wire)))?.ok_or("expected a request")?;
        assert_eq!(parsed.method, Method::Post);
        assert_eq!(parsed.path, "/v1/threads");
        assert_eq!(parsed.body, b"hello");
        assert_eq!(parsed.bearer_token(), Some("secret"));
        Ok(())
    }

    #[test]
    fn response_roundtrips_status_and_body() -> TestResult {
        let mut wire = Vec::new();
        write_response(&mut wire, &Response::new(201, "made it"))?;
        let parsed = read_response(&mut BufReader::new(Cursor::new(wire)))?;
        assert_eq!(parsed.status, 201);
        assert_eq!(parsed.text(), "made it");
        Ok(())
    }

    #[test]
    fn empty_stream_is_no_request() -> TestResult {
        let parsed = read_request(&mut BufReader::new(Cursor::new(Vec::new())))?;
        assert!(parsed.is_none());
        Ok(())
    }

    #[test]
    fn oversized_body_is_refused_before_reading_it() {
        let wire = b"POST / HTTP/1.1\r\nContent-Length: 999999999999\r\n\r\n".to_vec();
        let result = read_request(&mut BufReader::new(Cursor::new(wire)));
        assert!(matches!(result, Err(ProtocolError::TooLarge)));
    }

    #[test]
    fn unsupported_method_is_malformed() {
        let wire = b"PATCH / HTTP/1.1\r\n\r\n".to_vec();
        let result = read_request(&mut BufReader::new(Cursor::new(wire)));
        assert!(matches!(result, Err(ProtocolError::Malformed(_))));
    }
}
