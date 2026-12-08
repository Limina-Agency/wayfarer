//! A small HTTP/1.1 server side on `std`: one request per connection, read
//! with hard limits, answered, and the connection closed.
//!
//! It reads the request line, the headers and a body sized by
//! `Content-Length` or sent `chunked`, answers `Expect: 100-continue`, and
//! writes a response with `Connection: close`. No keep-alive, pipelining,
//! compression or TLS: the server is meant for localhost or behind a reverse
//! proxy that does those.

use std::io::{self, BufRead, Read, Write};

/// The most headers one request may carry.
const MAX_HEADERS: usize = 100;

/// How much of a request the server reads before it refuses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The request line and headers together, in bytes.
    pub max_head_bytes: usize,
    /// The body, in bytes (after chunked decoding).
    pub max_body_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_head_bytes: 256 * 1024,
            max_body_bytes: 16 * 1024 * 1024,
        }
    }
}

/// A request as read off the connection. `path` and `query` are as sent
/// (still percent-encoded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Header names in lower case, values trimmed, in the order sent.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// A request for `target` (`/path?query`) with no headers or body.
    pub fn new(method: &str, target: &str) -> Self {
        let (path, query) = split_target(target);
        Self {
            method: method.to_string(),
            path: path.to_string(),
            query: query.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// The request with `body`.
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// The first value of header `name` (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A response to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Headers besides `Content-Length` and `Connection`, which
    /// [`write_response`] sets.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// A JSON response.
    pub fn json(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
        }
    }

    /// A response with no body.
    pub fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// The response with header `name: value` added.
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_string(), value.into()));
        self
    }

    /// The first value of header `name` (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Why a request could not be read.
#[derive(Debug)]
pub enum HttpError {
    /// The connection closed (or timed out) before a request began: nothing
    /// to answer.
    Closed,
    /// Reading failed part-way (including a read timeout).
    Io(io::Error),
    /// The request is malformed.
    BadRequest(&'static str),
    /// The request line and headers are longer than
    /// [`Limits::max_head_bytes`], or there are too many headers.
    HeadTooLarge,
    /// The body is larger than [`Limits::max_body_bytes`].
    BodyTooLarge,
    /// A transfer coding other than `chunked`.
    NotImplemented(&'static str),
    /// Not HTTP/1.0 or HTTP/1.1.
    VersionNotSupported,
}

impl HttpError {
    /// The status to answer with, or none when there is no one to answer.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Closed => None,
            Self::Io(error) if is_timeout(error) => Some(408),
            Self::Io(_) => None,
            Self::BadRequest(_) => Some(400),
            Self::HeadTooLarge => Some(431),
            Self::BodyTooLarge => Some(413),
            Self::NotImplemented(_) => Some(501),
            Self::VersionNotSupported => Some(505),
        }
    }

    /// A short description for the error body.
    pub fn message(&self) -> String {
        match self {
            Self::Closed => "connection closed".into(),
            Self::Io(error) => error.to_string(),
            Self::BadRequest(what) => format!("malformed request: {what}"),
            Self::HeadTooLarge => "request line and headers too large".into(),
            Self::BodyTooLarge => "request body too large".into(),
            Self::NotImplemented(what) => format!("not implemented: {what}"),
            Self::VersionNotSupported => "only HTTP/1.0 and HTTP/1.1 are supported".into(),
        }
    }
}

impl From<io::Error> for HttpError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Reads one request from `reader`. `interim` receives `100 Continue` when
/// the client asks for it before sending a body.
pub fn read_request(
    reader: &mut impl BufRead,
    interim: &mut impl Write,
    limits: &Limits,
) -> Result<Request, HttpError> {
    let mut budget = limits.max_head_bytes;
    // A server should ignore empty lines before the request line (RFC 9112
    // section 2.2).
    let line = loop {
        let line = match read_line(reader, &mut budget) {
            Ok(line) => line,
            Err(HttpError::Io(error)) if is_timeout(&error) && budget == limits.max_head_bytes => {
                return Err(HttpError::Closed);
            }
            Err(error) => return Err(error),
        };
        if !line.is_empty() {
            break line;
        }
    };
    let line = std::str::from_utf8(&line).map_err(|_| HttpError::BadRequest("request line"))?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpError::BadRequest("request line"));
    };
    if method.is_empty() || !method.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return Err(HttpError::BadRequest("method"));
    }
    match version {
        "HTTP/1.1" | "HTTP/1.0" => {}
        _ if version.starts_with("HTTP/") => return Err(HttpError::VersionNotSupported),
        _ => return Err(HttpError::BadRequest("version")),
    }
    let target = origin_form(target)?;

    let mut headers = Vec::new();
    loop {
        let line = read_line(reader, &mut budget)?;
        if line.is_empty() {
            break;
        }
        if headers.len() == MAX_HEADERS {
            return Err(HttpError::HeadTooLarge);
        }
        if line[0] == b' ' || line[0] == b'\t' {
            return Err(HttpError::BadRequest("folded header"));
        }
        let line = std::str::from_utf8(&line).map_err(|_| HttpError::BadRequest("header"))?;
        let (name, value) = line
            .split_once(':')
            .ok_or(HttpError::BadRequest("header"))?;
        if name.is_empty() || name.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
            return Err(HttpError::BadRequest("header name"));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }

    let (path, query) = split_target(&target);
    let mut request = Request {
        method: method.to_string(),
        path: path.to_string(),
        query: query.to_string(),
        headers,
        body: Vec::new(),
    };
    request.body = read_body(reader, interim, &request, limits)?;
    Ok(request)
}

/// The path and query of a request target: origin form as sent, absolute
/// form with its scheme and authority dropped, `*` as is.
fn origin_form(target: &str) -> Result<String, HttpError> {
    if target.starts_with('/') || target == "*" {
        return Ok(target.to_string());
    }
    for scheme in ["http://", "https://"] {
        if let Some(rest) = target.strip_prefix(scheme) {
            return Ok(match rest.find('/') {
                Some(at) => rest[at..].to_string(),
                None => "/".to_string(),
            });
        }
    }
    Err(HttpError::BadRequest("request target"))
}

fn split_target(target: &str) -> (&str, &str) {
    // A fragment is never sent, but drop one if it is.
    let target = target.split('#').next().unwrap_or_default();
    target.split_once('?').unwrap_or((target, ""))
}

/// One line without its CRLF (or bare LF), charged to `budget`.
fn read_line(reader: &mut impl BufRead, budget: &mut usize) -> Result<Vec<u8>, HttpError> {
    let mut line = Vec::new();
    let read = reader
        .by_ref()
        .take(*budget as u64 + 1)
        .read_until(b'\n', &mut line)?;
    if read == 0 {
        return Err(HttpError::Closed);
    }
    if !line.ends_with(b"\n") {
        return Err(if read > *budget {
            HttpError::HeadTooLarge
        } else {
            HttpError::BadRequest("truncated")
        });
    }
    *budget -= read;
    line.pop();
    if line.ends_with(b"\r") {
        line.pop();
    }
    Ok(line)
}

fn read_body(
    reader: &mut impl BufRead,
    interim: &mut impl Write,
    request: &Request,
    limits: &Limits,
) -> Result<Vec<u8>, HttpError> {
    let expects_continue = request
        .header("expect")
        .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"));
    let send_continue = |interim: &mut dyn Write| -> io::Result<()> {
        if expects_continue {
            interim.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            interim.flush()?;
        }
        Ok(())
    };

    if let Some(coding) = request.header("transfer-encoding") {
        let last = coding.rsplit(',').next().unwrap_or_default().trim();
        if !last.eq_ignore_ascii_case("chunked") || coding.contains(',') {
            return Err(HttpError::NotImplemented("transfer coding"));
        }
        if request.header("content-length").is_some() {
            return Err(HttpError::BadRequest(
                "both Content-Length and Transfer-Encoding",
            ));
        }
        send_continue(interim)?;
        return read_chunked(reader, limits.max_body_bytes);
    }

    let mut length = None;
    for (name, value) in &request.headers {
        if name == "content-length" {
            let parsed: usize = value
                .parse()
                .map_err(|_| HttpError::BadRequest("Content-Length"))?;
            if length.is_some_and(|length| length != parsed) {
                return Err(HttpError::BadRequest("Content-Length"));
            }
            length = Some(parsed);
        }
    }
    let length = length.unwrap_or(0);
    if length > limits.max_body_bytes {
        return Err(HttpError::BodyTooLarge);
    }
    if length == 0 {
        return Ok(Vec::new());
    }
    send_continue(interim)?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            HttpError::BadRequest("body shorter than Content-Length")
        } else {
            HttpError::Io(error)
        }
    })?;
    Ok(body)
}

fn read_chunked(reader: &mut impl BufRead, max_body_bytes: usize) -> Result<Vec<u8>, HttpError> {
    let mut body = Vec::new();
    // Chunk-size lines and trailers have their own small budget.
    let mut budget = 64 * 1024;
    loop {
        let line = read_line(reader, &mut budget)?;
        let line = std::str::from_utf8(&line).map_err(|_| HttpError::BadRequest("chunk size"))?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size =
            usize::from_str_radix(size, 16).map_err(|_| HttpError::BadRequest("chunk size"))?;
        if size == 0 {
            // Trailers, up to the empty line.
            while !read_line(reader, &mut budget)?.is_empty() {}
            return Ok(body);
        }
        if body.len().saturating_add(size) > max_body_bytes {
            return Err(HttpError::BodyTooLarge);
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader
            .read_exact(&mut body[start..])
            .map_err(|_| HttpError::BadRequest("truncated chunk"))?;
        let mut crlf = [0; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|_| HttpError::BadRequest("truncated chunk"))?;
        if &crlf != b"\r\n" {
            return Err(HttpError::BadRequest("chunk"));
        }
    }
}

/// Writes `response` with `Content-Length` and `Connection: close`; without
/// the body when `head` (a `HEAD` request).
pub fn write_response(writer: &mut impl Write, response: &Response, head: bool) -> io::Result<()> {
    let mut out = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason_phrase(response.status)
    );
    for (name, value) in &response.headers {
        // Values come from the server, but never let one split the head.
        if name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
            continue;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    writer.write_all(out.as_bytes())?;
    if !head {
        writer.write_all(&response.body)?;
    }
    writer.flush()
}

/// The reason phrase of the statuses the server sends.
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// `text` with `%XX` escapes decoded (and `+` as a space when
/// `plus_as_space`, as in a query); none when an escape is malformed or the
/// result is not UTF-8.
pub fn percent_decode(text: &str, plus_as_space: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' => {
                let hex = bytes.get(at + 1..at + 3)?;
                let hex = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                at += 3;
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                at += 1;
            }
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// The `key=value` pairs of a query string, decoded, in order; empty pairs
/// (`a=1&&b=2`, a leading `&`) are skipped. None when one does not decode.
pub fn parse_query(query: &str) -> Option<Vec<(String, String)>> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((percent_decode(key, true)?, percent_decode(value, true)?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(raw: &[u8]) -> (Result<Request, HttpError>, Vec<u8>) {
        read_with(raw, &Limits::default())
    }

    fn read_with(raw: &[u8], limits: &Limits) -> (Result<Request, HttpError>, Vec<u8>) {
        let mut interim = Vec::new();
        let result = read_request(&mut io::BufReader::new(raw), &mut interim, limits);
        (result, interim)
    }

    #[test]
    fn reads_a_get_with_query() {
        let (request, interim) = read(
            b"GET /route/v1/driving/7.4,43.7;7.41,43.73?steps=true HTTP/1.1\r\nHost: x\r\n\r\n",
        );
        let request = request.unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/route/v1/driving/7.4,43.7;7.41,43.73");
        assert_eq!(request.query, "steps=true");
        assert_eq!(request.header("HOST"), Some("x"));
        assert!(request.body.is_empty());
        assert!(interim.is_empty());
    }

    #[test]
    fn reads_bodies_by_length_and_chunked() {
        let (request, interim) = read(
            b"POST /v1/route HTTP/1.1\r\nContent-Length: 4\r\nExpect: 100-continue\r\n\r\n{}{}",
        );
        assert_eq!(request.unwrap().body, b"{}{}");
        assert_eq!(interim, b"HTTP/1.1 100 Continue\r\n\r\n");

        let (request, _) = read(
            b"POST /v1/route HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3;x=y\r\nabc\r\n2\r\nde\r\n0\r\nTrailer: 1\r\n\r\n",
        );
        assert_eq!(request.unwrap().body, b"abcde");
    }

    #[test]
    fn refuses_what_is_too_large_or_malformed() {
        let small = Limits {
            max_head_bytes: 40,
            max_body_bytes: 3,
        };
        let long_head = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(64));
        assert!(matches!(
            read_with(long_head.as_bytes(), &small).0,
            Err(HttpError::HeadTooLarge)
        ));
        assert!(matches!(
            read_with(b"POST / HTTP/1.1\r\nContent-Length: 4\r\n\r\nabcd", &small).0,
            Err(HttpError::BodyTooLarge)
        ));
        assert!(matches!(
            read_with(
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n0\r\n\r\n",
                &Limits {
                    max_head_bytes: 100,
                    ..small
                }
            )
            .0,
            Err(HttpError::BodyTooLarge)
        ));
        for raw in [
            &b"GET /\r\n\r\n"[..],
            b"GET / HTTP/1.1 extra\r\n\r\n",
            b"GET nopath HTTP/1.1\r\n\r\n",
            b"GET / HTTP/1.1\r\nNoColon\r\n\r\n",
            b"GET / HTTP/1.1\r\nA: 1\r\n folded\r\n\r\n",
            b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nabc",
            b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
        ] {
            let error = read(raw).0.unwrap_err();
            assert_eq!(error.status(), Some(400), "{raw:?}: {error:?}");
        }
        assert_eq!(
            read(b"GET / HTTP/2.0\r\n\r\n").0.unwrap_err().status(),
            Some(505)
        );
        assert_eq!(
            read(b"POST / HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n")
                .0
                .unwrap_err()
                .status(),
            Some(501)
        );
        assert!(matches!(read(b"").0, Err(HttpError::Closed)));
    }

    #[test]
    fn absolute_targets_keep_their_path() {
        let (request, _) = read(b"\r\nGET http://localhost:5000/health?x=1 HTTP/1.0\r\n\r\n");
        let request = request.unwrap();
        assert_eq!(
            (request.path.as_str(), request.query.as_str()),
            ("/health", "x=1")
        );
    }

    #[test]
    fn writes_responses() {
        let mut out = Vec::new();
        let response = Response::json(200, b"{}".to_vec()).with_header("X-Bad", "a\r\nb");
        write_response(&mut out, &response, false).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\
             Connection: close\r\n\r\n{}"
        );
        let mut out = Vec::new();
        write_response(&mut out, &response, true).unwrap();
        assert!(out.ends_with(b"\r\n\r\n"));
    }

    #[test]
    fn decodes_percent_escapes_and_queries() {
        assert_eq!(
            percent_decode("7.4%2C43.7%3B7.5,43.8", false).unwrap(),
            "7.4,43.7;7.5,43.8"
        );
        assert_eq!(percent_decode("a+b", false).unwrap(), "a+b");
        assert_eq!(percent_decode("a+b", true).unwrap(), "a b");
        assert!(percent_decode("%zz", false).is_none());
        assert!(percent_decode("%c3", false).is_none());
        assert_eq!(
            parse_query("&overview=false&&hints=;;&steps").unwrap(),
            [
                ("overview".to_string(), "false".to_string()),
                ("hints".to_string(), ";;".to_string()),
                ("steps".to_string(), String::new()),
            ]
        );
    }
}
