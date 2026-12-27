//! The webhook receiver (M4): a small HTTP/1.1 server on the direct link's host address while
//! the link is managed and the receiver is on, optionally over TLS (HTTPS, the receivers'
//! certificate). One request per connection.
//!
//! Endpoints:
//! - `POST /webhook`: JSON (`title`, `message` / `body` / `text`, `severity` / `level` /
//!   `priority`, `tags`, `host`) or plain text; Alertmanager / Grafana alert payloads too.
//! - ntfy: `POST` / `PUT /<topic>` with the message as body and `Title` / `Priority` / `Tags`
//!   headers (or `X-…`, or query parameters), and JSON publishing to `POST /` with `topic`.
//! - Gotify: `POST /message` with JSON or a form (`title`, `message`, `priority` 0–10).
//! - `GET /` and `/health`: a short answer, for "test" buttons.
//!
//! Defences: only allowed senders (see [`crate::access`]); the token (constant-time check,
//! failures lock the address out like SMTP logins); strict request parsing against
//! smuggling (no Transfer-Encoding, one Content-Length, no obsolete line folding, limits on
//! head and body size, read timeouts); a per-minute budget; text is sanitized on the way into
//! the store.

use crate::access::{Guard, Policy as Access, Verdict};
use crate::app::App;
use crate::now;
use log::{info, warn};
use nlm_core::config::AppConfig;
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_core::smtp::{SmtpState, SyslogStatus};
use nlm_core::token::ct_eq;
use nlm_ipc::Event;
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinHandle;

pub const SECRET_TOKEN: &str = "webhook.token";

const MAX_CONNECTIONS: usize = 16;
const MAX_HEAD: usize = 16 * 1024;
const MAX_HEADERS: usize = 100;
const MAX_BODY: usize = 64 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const RECHECK: Duration = Duration::from_secs(5);
const RATE_PER_MINUTE: u32 = 60;

// ------------------------------------------------------------------------------- HTTP

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    /// Percent-decoded path.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn query(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// First of the headers, then of the query parameters, that is present.
    fn field(&self, headers: &[&str], query: &[&str]) -> Option<String> {
        headers
            .iter()
            .find_map(|h| self.header(h))
            .or_else(|| query.iter().find_map(|q| self.query(q)))
            .map(str::to_string)
    }

    fn content_type(&self) -> String {
        self.header("content-type")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    }
}

/// An HTTP error answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpError(pub u16, pub &'static str);

fn tchar(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn hexval(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decoding (and '+' as space when `form`).
pub fn percent_decode(s: &str, form: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match (hexval(b[i + 1]), hexval(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' if form => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_pairs(s: &str) -> Vec<(String, String)> {
    s.split('&')
        .filter(|p| !p.is_empty())
        .take(64)
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (percent_decode(k, true), percent_decode(v, true)),
            None => (percent_decode(p, true), String::new()),
        })
        .collect()
}

/// The request line and headers (without the final empty line). Returns method, target,
/// headers and the Content-Length.
/// Method, target, headers, Content-Length.
pub type Head = (String, String, Vec<(String, String)>, usize);

pub fn parse_head(head: &[u8]) -> Result<Head, HttpError> {
    let text = std::str::from_utf8(head).map_err(|_| HttpError(400, "header is not UTF-8"))?;
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap_or("");
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpError(400, "bad request line"));
    };
    if !method.chars().all(|c| c.is_ascii_uppercase()) || method.is_empty() {
        return Err(HttpError(400, "bad method"));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HttpError(505, "HTTP/1.0 or 1.1 only"));
    }
    if !target.starts_with('/') || target.chars().any(|c| c.is_control() || c == ' ') {
        return Err(HttpError(400, "bad target"));
    }
    let mut headers = Vec::new();
    for l in lines {
        if l.is_empty() {
            continue;
        }
        // Obsolete line folding is a smuggling vector: refuse it.
        if l.starts_with(' ') || l.starts_with('\t') {
            return Err(HttpError(400, "folded header"));
        }
        let Some((name, value)) = l.split_once(':') else {
            return Err(HttpError(400, "bad header"));
        };
        // No whitespace between name and colon (RFC 9112 §5.1).
        if name.is_empty() || !name.chars().all(tchar) {
            return Err(HttpError(400, "bad header name"));
        }
        if value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(HttpError(400, "control character in header"));
        }
        headers.push((name.to_ascii_lowercase(), value.trim_matches([' ', '\t']).to_string()));
        if headers.len() > MAX_HEADERS {
            return Err(HttpError(431, "too many headers"));
        }
    }
    if headers.iter().any(|(k, _)| k == "transfer-encoding") {
        return Err(HttpError(
            501,
            "Transfer-Encoding is not supported; send Content-Length",
        ));
    }
    let lengths: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k == "content-length")
        .map(|(_, v)| v.as_str())
        .collect();
    let length = match lengths.as_slice() {
        [] => 0,
        [one] if !one.is_empty() && one.len() <= 10 && one.chars().all(|c| c.is_ascii_digit()) => {
            one.parse::<usize>().map_err(|_| HttpError(400, "bad Content-Length"))?
        }
        _ => return Err(HttpError(400, "bad Content-Length")),
    };
    if length > MAX_BODY {
        return Err(HttpError(413, "body too large (64 KB at most)"));
    }
    if matches!(method, "POST" | "PUT") && lengths.is_empty() {
        return Err(HttpError(411, "Content-Length required"));
    }
    Ok((method.to_string(), target.to_string(), headers, length))
}

/// Reads one request (head within MAX_HEAD, body by Content-Length), with timeouts.
/// Answers `Expect: 100-continue` before reading the body.
pub async fn read_request<R: AsyncRead + AsyncWrite + Unpin>(r: &mut R) -> Result<Request, HttpError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    // The whole head within READ_TIMEOUT, not each read (slowloris, F8).
    let deadline = tokio::time::Instant::now() + READ_TIMEOUT;
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(HttpError(431, "header too large"));
        }
        let n = match tokio::time::timeout_at(deadline, r.read(&mut chunk)).await {
            Ok(Ok(0)) => return Err(HttpError(400, "connection closed")),
            Ok(Ok(n)) => n,
            Ok(Err(_)) => return Err(HttpError(400, "read error")),
            Err(_) => return Err(HttpError(408, "request timeout")),
        };
        buf.extend_from_slice(&chunk[..n]);
    };
    let (method, target, headers, length) = parse_head(&buf[..end])?;
    let mut body = buf[end + 4..].to_vec();
    if body.len() > length {
        // Pipelining is not offered: extra bytes are a smuggling attempt or a broken client.
        return Err(HttpError(400, "more data than Content-Length"));
    }
    if body.len() < length {
        let expect = headers
            .iter()
            .any(|(k, v)| k == "expect" && v.eq_ignore_ascii_case("100-continue"));
        if expect {
            let _ = r.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
            let _ = r.flush().await;
        }
        let mut rest = vec![0u8; length - body.len()];
        match tokio::time::timeout(READ_TIMEOUT, r.read_exact(&mut rest)).await {
            Ok(Ok(_)) => body.extend(rest),
            Ok(Err(_)) => return Err(HttpError(400, "body shorter than Content-Length")),
            Err(_) => return Err(HttpError(408, "request timeout")),
        }
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, parse_pairs(q)),
        None => (target.as_str(), Vec::new()),
    };
    Ok(Request {
        method,
        path: percent_decode(path, false),
        query,
        headers,
        body,
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    }
}

pub fn response(status: u16, json: &Value, extra: &[(&str, &str)]) -> Vec<u8> {
    let body = json.to_string();
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nServer: NasLanManager\r\n",
        reason(status),
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend(body.into_bytes());
    out
}

fn error_body(e: HttpError) -> Vec<u8> {
    let extra: &[(&str, &str)] = if e.0 == 401 {
        &[("WWW-Authenticate", "Bearer realm=\"NasLanManager\"")]
    } else {
        &[]
    };
    response(
        e.0,
        &serde_json::json!({ "code": e.0, "http": e.0, "error": e.1 }),
        extra,
    )
}

// ------------------------------------------------------------------------------ tokens

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let s = s.trim_end_matches('=');
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for &c in s.as_bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Tokens offered by a request: `Authorization: Bearer t`, `Basic` (the password, or the
/// user when the password is empty), `X-Gotify-Key`, `?token=`, ntfy's `?auth=`
/// (base64 of an Authorization value).
pub fn offered_tokens(req: &Request) -> Vec<String> {
    let mut out = Vec::new();
    let mut from_auth = |v: &str| {
        let (scheme, rest) = v.trim().split_once(' ').unwrap_or((v, ""));
        match scheme.to_ascii_lowercase().as_str() {
            "bearer" => out.push(rest.trim().to_string()),
            "basic" => {
                if let Some(Ok(s)) = b64_decode(rest.trim()).map(String::from_utf8) {
                    let (user, pass) = s.split_once(':').unwrap_or((&s, ""));
                    out.push(if pass.is_empty() { user } else { pass }.to_string());
                }
            }
            _ => {}
        }
    };
    if let Some(v) = req.header("authorization") {
        from_auth(v);
    }
    if let Some(Ok(v)) = req.query("auth").and_then(b64_decode).map(String::from_utf8) {
        from_auth(&v);
    }
    if let Some(v) = req.header("x-gotify-key") {
        out.push(v.to_string());
    }
    if let Some(v) = req.query("token") {
        out.push(v.to_string());
    }
    out
}

pub fn token_ok(req: &Request, token: &[u8]) -> bool {
    !token.is_empty() && offered_tokens(req).iter().any(|t| ct_eq(t.as_bytes(), token))
}

// ---------------------------------------------------------------------------- payloads

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Json,
    Ntfy,
    Gotify,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Kind::Json => "json",
            Kind::Ntfy => "ntfy",
            Kind::Gotify => "gotify",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Health,
    Publish(Kind, Payload),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Payload {
    pub title: Option<String>,
    pub message: String,
    pub severity: Option<Severity>,
    pub tags: Vec<String>,
    /// Host named by the sender (shown next to its address).
    pub host: Option<String>,
    pub topic: Option<String>,
    /// As sent (ntfy 1–5, Gotify 0–10), echoed in answers.
    pub priority: Option<i64>,
}

pub fn severity_name(s: &str) -> Option<Severity> {
    Some(match s.trim().to_ascii_lowercase().as_str() {
        "debug" | "trace" => Severity::Debug,
        "info" | "information" | "informational" | "ok" | "resolved" | "success" => Severity::Info,
        "notice" | "low" => Severity::Notice,
        "warning" | "warn" | "medium" => Severity::Warning,
        "error" | "err" | "high" | "failure" | "failed" | "firing" => Severity::Error,
        "critical" | "crit" | "fatal" | "alert" | "emergency" | "emerg" | "urgent" | "disaster" => Severity::Critical,
        _ => return None,
    })
}

/// ntfy priorities: 1 min, 2 low, 3 default, 4 high, 5 max / urgent.
pub fn ntfy_priority(v: &str) -> Option<(i64, Severity)> {
    let p = match v.trim().to_ascii_lowercase().as_str() {
        "1" | "min" => 1,
        "2" | "low" => 2,
        "3" | "default" => 3,
        "4" | "high" => 4,
        "5" | "max" | "urgent" => 5,
        _ => return None,
    };
    Some((p, ntfy_severity(p)))
}

fn ntfy_severity(p: i64) -> Severity {
    match p {
        ..=2 => Severity::Info,
        3 => Severity::Notice,
        4 => Severity::Warning,
        _ => Severity::Error,
    }
}

/// Gotify priorities 0–10.
fn gotify_severity(p: i64) -> Severity {
    match p {
        ..=1 => Severity::Info,
        2..=4 => Severity::Notice,
        5..=7 => Severity::Warning,
        _ => Severity::Error,
    }
}

fn valid_topic(t: &str) -> bool {
    (1..=64).contains(&t.len())
        && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !matches!(t, "webhook" | "message" | "health" | "v1" | "docs" | "static")
}

fn tags_of(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).map(str::to_string).collect(),
        Some(Value::String(s)) => split_tags(s),
        _ => Vec::new(),
    }
}

fn split_tags(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .take(16)
        .map(|t| t.chars().take(40).collect())
        .collect()
}

fn text_of(o: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match o.get(*k) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

fn body_text(req: &Request) -> String {
    String::from_utf8_lossy(&req.body).trim().to_string()
}

/// Alertmanager / Grafana alert payloads ({"alerts": [...], "status": ...}).
fn alerts(o: &serde_json::Map<String, Value>) -> Option<Payload> {
    let list = o.get("alerts")?.as_array()?;
    let status = o.get("status").and_then(Value::as_str).unwrap_or("");
    let common = |k: &str, f: &str| {
        o.get(k)
            .and_then(|v| v.get(f))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let first = list.first();
    let label = |f: &str| {
        first
            .and_then(|a| a.get("labels"))
            .and_then(|l| l.get(f))
            .and_then(Value::as_str)
    };
    let annotation = |f: &str| {
        first
            .and_then(|a| a.get("annotations"))
            .and_then(|l| l.get(f))
            .and_then(Value::as_str)
    };
    let name = common("commonLabels", "alertname")
        .or_else(|| label("alertname").map(str::to_string))
        .or_else(|| o.get("title").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "alert".into());
    let summary = common("commonAnnotations", "summary").or_else(|| annotation("summary").map(str::to_string));
    let mut lines = Vec::new();
    for a in list.iter().take(20) {
        let get = |m: &str, f: &str| a.get(m).and_then(|l| l.get(f)).and_then(Value::as_str).unwrap_or("");
        let text = [get("annotations", "summary"), get("annotations", "description")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" — ");
        let st = a.get("status").and_then(Value::as_str).unwrap_or(status);
        lines.push(
            format!("[{st}] {} {text}", get("labels", "alertname"))
                .trim()
                .to_string(),
        );
    }
    let severity = if status == "resolved" {
        Some(Severity::Info)
    } else {
        common("commonLabels", "severity")
            .as_deref()
            .or_else(|| label("severity"))
            .and_then(severity_name)
            .or(Some(Severity::Warning))
    };
    Some(Payload {
        title: Some(match summary {
            Some(s) => format!("[{}] {name}: {s}", status.to_uppercase()),
            None => format!("[{}] {name}", status.to_uppercase()),
        }),
        message: lines.join("\n"),
        severity,
        tags: vec!["alert".into()],
        host: label("instance").map(str::to_string),
        topic: None,
        priority: None,
    })
}

fn json_payload(req: &Request) -> Result<Payload, HttpError> {
    let v: Value = serde_json::from_slice(&req.body).map_err(|_| HttpError(400, "invalid JSON"))?;
    let Value::Object(o) = v else {
        return Err(HttpError(400, "JSON object expected"));
    };
    if let Some(p) = alerts(&o) {
        return Ok(p);
    }
    let message = text_of(&o, &["message", "body", "text", "content", "description", "msg"]).unwrap_or_else(|| {
        let mut s = serde_json::to_string_pretty(&o).unwrap_or_default();
        s.truncate(s.floor_char_boundary(8000));
        s
    });
    let severity = text_of(&o, &["severity", "level", "status"])
        .and_then(|s| severity_name(&s).or_else(|| s.parse::<u8>().ok().filter(|n| *n <= 7).map(Severity::from_syslog)))
        .or_else(|| text_of(&o, &["priority"]).and_then(|p| ntfy_priority(&p)).map(|x| x.1));
    Ok(Payload {
        title: text_of(&o, &["title", "subject", "summary", "name"]),
        message,
        severity,
        tags: tags_of(o.get("tags")),
        host: text_of(&o, &["host", "hostname", "source", "origin", "device"]),
        topic: None,
        priority: None,
    })
}

fn ntfy_payload(req: &Request, topic: &str) -> Payload {
    let title = req.field(&["x-title", "title", "ti", "t"], &["title", "t"]);
    let pr = req
        .field(&["x-priority", "priority", "prio", "p"], &["priority", "prio", "p"])
        .and_then(|p| ntfy_priority(&p));
    let tags = req
        .field(&["x-tags", "tags", "tag", "ta"], &["tags", "tag", "ta"])
        .map(|t| split_tags(&t))
        .unwrap_or_default();
    let message = req
        .field(&["x-message", "message", "m"], &["message", "m"])
        .unwrap_or_else(|| body_text(req));
    Payload {
        title,
        message: if message.is_empty() {
            "triggered".into()
        } else {
            message
        },
        severity: pr.map(|p| p.1),
        tags,
        host: None,
        topic: Some(topic.to_string()),
        priority: pr.map(|p| p.0),
    }
}

fn ntfy_json(o: &serde_json::Map<String, Value>) -> Result<Payload, HttpError> {
    let topic = text_of(o, &["topic"])
        .filter(|t| valid_topic(t))
        .ok_or(HttpError(400, "invalid topic"))?;
    let pr = o.get("priority").and_then(|p| match p {
        Value::Number(n) => n.as_i64().map(|n| (n, ntfy_severity(n))),
        Value::String(s) => ntfy_priority(s),
        _ => None,
    });
    Ok(Payload {
        title: text_of(o, &["title"]),
        message: text_of(o, &["message"]).unwrap_or_else(|| "triggered".into()),
        severity: pr.map(|p| p.1),
        tags: tags_of(o.get("tags")),
        host: None,
        topic: Some(topic),
        priority: pr.map(|p| p.0),
    })
}

fn gotify_payload(req: &Request) -> Result<Payload, HttpError> {
    let (title, message, priority) = if req.content_type() == "application/x-www-form-urlencoded" {
        let f = parse_pairs(&String::from_utf8_lossy(&req.body));
        let get = |k: &str| f.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        (
            get("title"),
            get("message"),
            get("priority").and_then(|p| p.parse().ok()),
        )
    } else {
        let v: Value = serde_json::from_slice(&req.body).map_err(|_| HttpError(400, "invalid JSON"))?;
        let o = v.as_object().ok_or(HttpError(400, "JSON object expected"))?;
        (
            text_of(o, &["title"]),
            text_of(o, &["message"]),
            o.get("priority").and_then(Value::as_i64),
        )
    };
    let message = message.ok_or(HttpError(400, "message is required"))?;
    Ok(Payload {
        title,
        message,
        severity: priority.map(gotify_severity),
        tags: Vec::new(),
        host: None,
        topic: None,
        priority,
    })
}

/// What a request asks for.
pub fn route(req: &Request) -> Result<Route, HttpError> {
    let path = req.path.trim_end_matches('/');
    let publish = matches!(req.method.as_str(), "POST" | "PUT");
    match (req.method.as_str(), path) {
        ("GET" | "HEAD", "" | "/health" | "/v1/health") => Ok(Route::Health),
        (_, "/webhook") if publish => {
            let ct = req.content_type();
            if ct == "application/json" || (ct.is_empty() && req.body.first() == Some(&b'{')) {
                json_payload(req).map(|p| Route::Publish(Kind::Json, p))
            } else {
                let text = body_text(req);
                let title = req.field(&["x-title", "title"], &["title"]);
                let severity = req
                    .field(
                        &["x-severity", "severity", "x-priority", "priority"],
                        &["severity", "priority"],
                    )
                    .and_then(|s| severity_name(&s).or_else(|| ntfy_priority(&s).map(|x| x.1)));
                Ok(Route::Publish(
                    Kind::Json,
                    Payload {
                        title,
                        message: text,
                        severity,
                        ..Default::default()
                    },
                ))
            }
        }
        (_, "/message") if publish => gotify_payload(req).map(|p| Route::Publish(Kind::Gotify, p)),
        ("POST", "") => {
            let v: Value = serde_json::from_slice(&req.body).map_err(|_| HttpError(400, "invalid JSON"))?;
            let o = v.as_object().ok_or(HttpError(400, "JSON object expected"))?;
            ntfy_json(o).map(|p| Route::Publish(Kind::Ntfy, p))
        }
        // `PUT /` leaves an empty path here (fuzzing found a panic on `&p[1..]`).
        (_, p) if publish && p.strip_prefix('/').is_some_and(|t| valid_topic(t) && !t.contains('/')) => {
            Ok(Route::Publish(Kind::Ntfy, ntfy_payload(req, &p[1..])))
        }
        ("GET" | "HEAD" | "POST" | "PUT", _) => Err(HttpError(404, "not found")),
        _ => Err(HttpError(405, "method not allowed")),
    }
}

pub fn to_notification(k: Kind, p: &Payload, peer: IpAddr, received_at: i64) -> NewNotification {
    let first_line = p.message.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let title =
        p.title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| match (&p.topic, first_line.is_empty()) {
                (_, false) => first_line.chars().take(160).collect(),
                (Some(t), true) => t.clone(),
                (None, true) => "Webhook".into(),
            });
    let severity = p
        .severity
        .unwrap_or_else(|| match nlm_smtp::convert::guess_severity(&title, &p.message) {
            Severity::Info => Severity::Notice,
            s => s,
        });
    let mut tags = vec!["webhook".to_string(), k.tag().to_string()];
    if let Some(t) = &p.topic {
        tags.push(t.clone());
    }
    tags.extend(p.tags.iter().cloned());
    let origin = match &p.host {
        Some(h) => format!("{} ({peer})", h.chars().take(64).collect::<String>()),
        None => peer.to_string(),
    };
    NewNotification {
        source: Source::Webhook,
        origin,
        severity,
        title,
        body: p.message.clone(),
        tags,
        raw: None,
        dedupe_key: Some(format!(
            "webhook:{peer}:{}:{}",
            p.topic.as_deref().unwrap_or(""),
            p.title.as_deref().unwrap_or(first_line)
        )),
        received_at,
    }
    .clamp()
}

/// The success answer each client family expects.
fn published(k: Kind, p: &Payload, id: i64, t: i64) -> Value {
    match k {
        Kind::Json => serde_json::json!({ "ok": true, "id": id }),
        Kind::Ntfy => serde_json::json!({
            "id": format!("nlm{id}"),
            "time": t,
            "event": "message",
            "topic": p.topic,
            "title": p.title,
            "message": p.message,
            "priority": p.priority,
            "tags": p.tags,
        }),
        Kind::Gotify => serde_json::json!({
            "id": id,
            "appid": 1,
            "title": p.title,
            "message": p.message,
            "priority": p.priority.unwrap_or(0),
            "date": t,
        }),
    }
}

// ------------------------------------------------------------------------------ runtime

#[derive(Clone, Default)]
pub struct WebhookHandle {
    status: Arc<Mutex<SyslogStatus>>,
    nudge: Arc<Notify>,
    guard: Arc<Guard>,
}

impl WebhookHandle {
    pub fn status(&self) -> SyslogStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn nudge(&self) {
        self.nudge.notify_one();
    }
}

fn update(app: &App, h: &WebhookHandle, f: impl FnOnce(&mut SyslogStatus)) {
    let changed = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        (*st != before).then(|| st.clone())
    };
    if let Some(st) = changed {
        let _ = app.event_sender().send(Event::Webhook(st));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Listen {
    addr: SocketAddr,
    tls: bool,
    allow_legacy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    Off,
    NotManaged,
    Listen(Listen),
}

fn want(cfg: &AppConfig) -> Want {
    if !cfg.webhook.enabled {
        return Want::Off;
    }
    match cfg.webhook_port() {
        Some(port) => Want::Listen(Listen {
            addr: SocketAddr::from((cfg.network.host_address, port)),
            tls: cfg.webhook.tls,
            allow_legacy: cfg.tls.allow_legacy,
        }),
        None => Want::NotManaged,
    }
}

/// Applied in place (no new socket).
#[derive(Clone, PartialEq, Eq)]
struct Settings {
    access: Access,
    /// Some: required (empty = none stored: every request is refused).
    token: Option<Vec<u8>>,
    min: Severity,
}

struct Sink {
    app: Arc<App>,
    h: WebhookHandle,
    settings: Mutex<Settings>,
    rate: Mutex<(i64, u32)>,
}

impl Sink {
    fn settings(&self) -> Settings {
        self.settings.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn refuse(&self, peer: IpAddr, why: String) {
        update(&self.app, &self.h, |s| {
            s.refused += 1;
            s.last_refused = Some(format!("{peer}: {why}"));
        });
    }

    fn admit(&self, peer: IpAddr) -> bool {
        let v = self.h.guard.check(&self.settings().access, peer);
        if v == Verdict::Allowed {
            return true;
        }
        self.refuse(peer, v.describe());
        let (app, h) = (self.app.clone(), self.h.clone());
        tokio::spawn(async move { h.guard.report(&app, "Webhook", peer, &v).await });
        false
    }

    fn allow_rate(&self, t: i64) -> bool {
        let mut r = self.rate.lock().unwrap_or_else(|p| p.into_inner());
        if r.0 != t / 60 {
            *r = (t / 60, 0);
        }
        r.1 += 1;
        r.1 <= RATE_PER_MINUTE
    }

    /// Handles one request; returns the answer.
    async fn handle(&self, req: Request, peer: IpAddr) -> Vec<u8> {
        let route = match route(&req) {
            Ok(r) => r,
            Err(e) => return error_body(e),
        };
        let s = self.settings();
        if let Some(token) = &s.token {
            if !token_ok(&req, token) {
                let why = if offered_tokens(&req).is_empty() {
                    "no token"
                } else {
                    "wrong token"
                };
                self.refuse(peer, format!("{why} ({} {})", req.method, req.path));
                if !offered_tokens(&req).is_empty() && self.h.guard.login_failed(peer) {
                    let v = Verdict::LockedOut;
                    self.refuse(peer, v.describe());
                    self.h.guard.report(&self.app, "Webhook", peer, &v).await;
                }
                return error_body(HttpError(401, "unauthorized: token required"));
            }
        }
        let (kind, payload) = match route {
            Route::Health => {
                return response(
                    200,
                    &serde_json::json!({ "healthy": true, "server": "NasLanManager" }),
                    &[],
                )
            }
            Route::Publish(k, p) => (k, p),
        };
        let t = now();
        let mut note = to_notification(kind, &payload, peer, t);
        if req
            .header("user-agent")
            .is_some_and(|u| u.starts_with("NasLanManager/"))
        {
            note.tags.push(nlm_core::forward::FORWARDED_TAG.into());
        }
        if note.severity < s.min {
            update(&self.app, &self.h, |s| s.filtered += 1);
            return response(200, &published(kind, &payload, 0, t), &[]);
        }
        if !self.allow_rate(t) {
            update(&self.app, &self.h, |s| s.rate_limited += 1);
            return error_body(HttpError(429, "too many messages; try again in a minute"));
        }
        match self.app.ingest(note).await {
            Ok(o) => {
                update(&self.app, &self.h, |s| {
                    s.received += 1;
                    s.last_received = Some(t);
                });
                response(200, &published(kind, &payload, o.id(), t), &[])
            }
            Err(e) => {
                warn!("webhook: storing a message from {peer} failed: {e}");
                error_body(HttpError(500, "storage error"))
            }
        }
    }
}

fn settings(app: &App, cfg: &AppConfig) -> Settings {
    Settings {
        access: Access::from_config(cfg),
        token: cfg
            .webhook
            .require_token
            .then(|| app.secret(SECRET_TOKEN).unwrap_or_default()),
        min: cfg.webhook.min_severity,
    }
}

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> WebhookHandle {
    let h = WebhookHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut current: Option<(Want, Option<JoinHandle<()>>)> = None;
        let mut bound_fp: Option<String> = None;
        let mut sink_now: Option<Arc<Sink>> = None;
        loop {
            let cfg = app.config().await;
            let w = want(&cfg);
            let next = settings(&app, &cfg);
            let token_set = app.secret(SECRET_TOKEN).is_some_and(|t| !t.is_empty());
            update(&app, &h, |s| s.token_set = Some(token_set));
            if let Some(sink) = &sink_now {
                *sink.settings.lock().unwrap_or_else(|p| p.into_inner()) = next.clone();
            }
            let stale_cert = bound_fp
                .as_deref()
                .is_some_and(|fp| crate::smtp::certificate_outdated(&app, fp, cfg.network.host_address));
            // A finished task is rebound.
            if stale_cert
                || !matches!(&current, Some((cw, t)) if *cw == w && !t.as_ref().is_some_and(|t| t.is_finished()))
            {
                sink_now = None;
                if let Some((_, Some(task))) = current.take() {
                    task.abort();
                    let _ = task.await;
                }
                bound_fp = None;
                let quiet = |state| {
                    update(&app, &h, |s| {
                        s.state = state;
                        s.listen = None;
                        s.tls = false;
                    })
                };
                match &w {
                    Want::Off => {
                        quiet(SmtpState::Off);
                        current = Some((w, None));
                    }
                    Want::NotManaged => {
                        quiet(SmtpState::NotManaged);
                        current = Some((w, None));
                    }
                    Want::Listen(l) => match bind(&app, l).await {
                        Ok((tcp, tls)) => {
                            info!(
                                "webhook: listening on {} ({})",
                                l.addr,
                                if tls.is_some() { "HTTPS" } else { "HTTP" }
                            );
                            bound_fp = tls.as_ref().map(|a| a.fingerprint.clone());
                            let sink = Arc::new(Sink {
                                app: app.clone(),
                                h: h.clone(),
                                settings: Mutex::new(next),
                                rate: Mutex::new((0, 0)),
                            });
                            let task = tokio::spawn(accept_loop(tcp, sink.clone(), tls));
                            let (addr, with_tls) = (l.addr.to_string(), l.tls);
                            update(&app, &h, |s| {
                                s.state = SmtpState::Listening;
                                s.listen = Some(addr);
                                s.tls = with_tls;
                            });
                            sink_now = Some(sink);
                            current = Some((w, Some(task)));
                        }
                        Err(e) => {
                            let msg = format!("{}: {e}", l.addr);
                            if !matches!(&h.status().state, SmtpState::Waiting(m) if *m == msg) {
                                warn!("webhook: cannot listen on {msg}");
                            }
                            let addr = l.addr.to_string();
                            update(&app, &h, |s| {
                                s.state = SmtpState::Waiting(msg.clone());
                                s.listen = Some(addr);
                            });
                        }
                    },
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(RECHECK) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
        if let Some((_, Some(task))) = current {
            task.abort();
        }
    });
    handle
}

async fn bind(app: &App, l: &Listen) -> Result<(TcpListener, Option<crate::tlsaccept::Acceptors>), String> {
    let tls = if l.tls {
        let host = match l.addr.ip() {
            IpAddr::V4(v) => v,
            IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
        };
        Some(
            crate::smtp::receiver_tls(app, host, l.allow_legacy)
                .await
                .map_err(|e| format!("TLS: {e}"))?,
        )
    } else {
        None
    };
    let tcp = TcpListener::bind(l.addr).await.map_err(|e| e.to_string())?;
    Ok((tcp, tls))
}

async fn accept_loop(l: TcpListener, sink: Arc<Sink>, tls: Option<crate::tlsaccept::Acceptors>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok((stream, peer)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        };
        if !sink.admit(peer.ip()) || !sink.h.guard.admit_connection(peer.ip()) {
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let (sink, tls) = (sink.clone(), tls.clone());
        tokio::spawn(async move {
            match tls {
                Some(t) => match crate::tlsaccept::accept(&t, stream).await {
                    Ok((s, _)) => serve(s, peer.ip(), &sink).await,
                    Err(e) => info!("webhook: {peer}: {e}"),
                },
                None => {
                    let mut first = [0u8; 1];
                    if matches!(
                        tokio::time::timeout(READ_TIMEOUT, stream.peek(&mut first)).await,
                        Ok(Ok(1))
                    ) && first[0] == 0x16
                    {
                        sink.refuse(
                            peer.ip(),
                            "HTTPS (TLS) sent to the plain HTTP port; use http:// or turn on TLS".into(),
                        );
                        return;
                    }
                    serve(stream, peer.ip(), &sink).await;
                }
            }
            drop(permit);
        });
    }
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, peer: IpAddr, sink: &Sink) {
    let answer = match read_request(&mut stream).await {
        Ok(req) => sink.handle(req, peer).await,
        Err(e) => error_body(e),
    };
    let _ = tokio::time::timeout(READ_TIMEOUT, async {
        let _ = stream.write_all(&answer).await;
        let _ = stream.shutdown().await;
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request that once panicked the receiver (found by fuzzing).
    #[test]
    fn put_to_the_root_is_refused_not_a_panic() {
        let req = Request {
            method: "PUT".into(),
            path: "/".into(),
            query: Vec::new(),
            headers: vec![("content-length".into(), "2".into())],
            body: b"hi".to_vec(),
        };
        assert!(matches!(route(&req), Err(HttpError(404, _))));
    }

    fn req(raw: &str) -> Result<Request, HttpError> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async { read_request(&mut tokio::io::join(raw.as_bytes(), tokio::io::sink())).await })
    }

    fn post(path: &str, headers: &str, body: &str) -> Request {
        req(&format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .unwrap()
    }

    #[test]
    fn strict_parsing() {
        let r = post("/webhook?token=a%20b", "Content-Type: application/json\r\n", "{}");
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/webhook"));
        assert_eq!(r.query("token"), Some("a b"));
        assert_eq!(r.header("Content-Type"), Some("application/json"));
        let bad = [
            ("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n", 501),
            (
                "POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
                400,
            ),
            ("POST / HTTP/1.1\r\nContent-Length : 1\r\n\r\na", 400),
            ("POST / HTTP/1.1\r\nX: a\r\n b\r\nContent-Length: 0\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: +1\r\n\r\na", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n", 413),
            ("POST / HTTP/1.1\r\n\r\n", 411),
            ("POST / HTTP/2\r\nContent-Length: 0\r\n\r\n", 505),
            ("GET http://x/ HTTP/1.1\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 1\r\n\r\nab", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab", 400),
        ];
        for (raw, code) in bad {
            assert_eq!(req(raw).err().map(|e| e.0), Some(code), "{raw:?}");
        }
        let huge = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(20_000));
        assert_eq!(req(&huge).err().map(|e| e.0), Some(431));
        assert_eq!(percent_decode("%e4%b8%ad%zz+", false), "中%zz+");
        assert_eq!(percent_decode("a+b%", true), "a b%");
    }

    #[test]
    fn tokens_from_everywhere() {
        let t = b"0123456789abcdef";
        let ok = [
            "Authorization: Bearer 0123456789abcdef\r\n",
            // "user:0123456789abcdef" and ":0123456789abcdef"
            "Authorization: Basic dXNlcjowMTIzNDU2Nzg5YWJjZGVm\r\n",
            "Authorization: Basic OjAxMjM0NTY3ODlhYmNkZWY=\r\n",
            "X-Gotify-Key: 0123456789abcdef\r\n", // gitleaks:allow (made-up test token)
        ];
        for h in ok {
            assert!(token_ok(&post("/t", h, "x"), t), "{h}");
        }
        assert!(token_ok(&post("/t?token=0123456789abcdef", "", "x"), t)); // gitleaks:allow (made-up test token)

        // ntfy ?auth= (base64 of "Bearer 0123456789abcdef").
        assert!(token_ok(&post("/t?auth=QmVhcmVyIDAxMjM0NTY3ODlhYmNkZWY", "", "x"), t)); // gitleaks:allow (base64 of the made-up test token)
        assert!(!token_ok(
            &post("/t", "Authorization: Bearer 0123456789abcdeX\r\n", "x"),
            t
        ));
        assert!(!token_ok(&post("/t", "", "x"), t));
        assert!(!token_ok(&post("/t", "Authorization: Bearer \r\n", "x"), b""));
    }

    #[test]
    fn payloads() {
        let peer: IpAddr = "192.168.137.92".parse().unwrap();
        // ntfy with headers.
        let r = post(
            "/nas-alerts",
            "Title: Disk full\r\nPriority: urgent\r\nTags: disk,raid\r\n",
            "Volume 1 is 98% full",
        );
        let Ok(Route::Publish(k, p)) = route(&r) else { panic!() };
        assert_eq!(k, Kind::Ntfy);
        let n = to_notification(k, &p, peer, 1);
        assert_eq!((n.title.as_str(), n.severity), ("Disk full", Severity::Error));
        assert_eq!(n.body, "Volume 1 is 98% full");
        assert_eq!(n.tags, ["webhook", "ntfy", "nas-alerts", "disk", "raid"]);
        assert_eq!(n.source, Source::Webhook);
        // ntfy with query parameters and JSON publishing.
        let r = post("/backup?title=Done&priority=2", "", "Backup finished");
        let Ok(Route::Publish(_, p)) = route(&r) else { panic!() };
        assert_eq!((p.title.as_deref(), p.severity), (Some("Done"), Some(Severity::Info)));
        let r = post(
            "/",
            "",
            r#"{"topic":"ups","message":"On battery","priority":4,"tags":["power"]}"#,
        );
        let Ok(Route::Publish(Kind::Ntfy, p)) = route(&r) else {
            panic!()
        };
        assert_eq!((p.topic.as_deref(), p.severity), (Some("ups"), Some(Severity::Warning)));
        // Gotify JSON and form.
        let r = post(
            "/message",
            "Content-Type: application/json\r\n",
            r#"{"title":"T","message":"M","priority":8}"#,
        );
        let Ok(Route::Publish(Kind::Gotify, p)) = route(&r) else {
            panic!()
        };
        assert_eq!((p.message.as_str(), p.severity), ("M", Some(Severity::Error)));
        let r = post(
            "/message",
            "Content-Type: application/x-www-form-urlencoded\r\n",
            "title=Hi&message=a+b&priority=5",
        );
        let Ok(Route::Publish(Kind::Gotify, p)) = route(&r) else {
            panic!()
        };
        assert_eq!((p.title.as_deref(), p.message.as_str()), (Some("Hi"), "a b"));
        // Generic JSON, text, alerts.
        let r = post(
            "/webhook",
            "Content-Type: application/json\r\n",
            r#"{"title":"Fan","message":"Fan 2 stopped","severity":"critical","host":"TS-453"}"#,
        );
        let Ok(Route::Publish(Kind::Json, p)) = route(&r) else {
            panic!()
        };
        let n = to_notification(Kind::Json, &p, peer, 1);
        assert_eq!(
            (n.severity, n.origin.as_str()),
            (Severity::Critical, "TS-453 (192.168.137.92)")
        );
        let r = post(
            "/webhook",
            "Content-Type: text/plain\r\nX-Title: Plain\r\n",
            "line one\nline two",
        );
        let Ok(Route::Publish(_, p)) = route(&r) else { panic!() };
        assert_eq!(p.title.as_deref(), Some("Plain"));
        let am = r#"{"status":"firing","commonLabels":{"alertname":"DiskHot","severity":"critical"},
            "commonAnnotations":{"summary":"Disk 3 at 60 C"},
            "alerts":[{"status":"firing","labels":{"alertname":"DiskHot","instance":"nas:9100"},
            "annotations":{"description":"temperature high"}}]}"#;
        let r = post("/webhook", "Content-Type: application/json\r\n", am);
        let Ok(Route::Publish(_, p)) = route(&r) else { panic!() };
        assert_eq!(p.title.as_deref(), Some("[FIRING] DiskHot: Disk 3 at 60 C"));
        assert_eq!(p.severity, Some(Severity::Critical));
        assert!(p.message.contains("temperature high"));
        // Errors.
        assert_eq!(
            route(&post("/webhook", "Content-Type: application/json\r\n", "{bad"))
                .err()
                .map(|e| e.0),
            Some(400)
        );
        assert_eq!(route(&post("/a/b", "", "x")).err().map(|e| e.0), Some(404));
        assert_eq!(
            route(&post("/message", "Content-Type: application/json\r\n", "{}"))
                .err()
                .map(|e| e.0),
            Some(400)
        );
        assert_eq!(route(&req("GET /health HTTP/1.1\r\n\r\n").unwrap()), Ok(Route::Health));
        assert_eq!(
            route(&req("DELETE /x HTTP/1.1\r\n\r\n").unwrap()).err().map(|e| e.0),
            Some(405)
        );
    }

    #[tokio::test]
    async fn over_tcp() {
        use tokio::io::AsyncReadExt;
        let dir = std::env::temp_dir().join(format!("nlm-webhook-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let mut c = AppConfig::default();
        c.senders.allow_local = true;
        let sink = Arc::new(Sink {
            app: app.clone(),
            h: WebhookHandle::default(),
            settings: Mutex::new(Settings {
                access: Access::from_config(&c),
                token: Some(b"0123456789abcdef".to_vec()),
                min: Severity::Info,
            }),
            rate: Mutex::new((0, 0)),
        });
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let task = tokio::spawn(accept_loop(l, sink.clone(), None));
        let send = |raw: String| async move {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(raw.as_bytes()).await.unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out).await;
            out
        };
        let body = "Volume degraded";
        let ok = send(format!(
            "POST /nas?title=RAID HTTP/1.1\r\nAuthorization: Bearer 0123456789abcdef\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .await;
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains("\"event\":\"message\""));
        let denied = send(format!(
            "POST /nas HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .await;
        assert!(
            denied.starts_with("HTTP/1.1 401") && denied.contains("WWW-Authenticate"),
            "{denied}"
        );
        let health = send("GET /health HTTP/1.1\r\nX-Gotify-Key: 0123456789abcdef\r\n\r\n".into()).await; // gitleaks:allow (made-up test token)
        assert!(health.starts_with("HTTP/1.1 200"));
        // Expect: 100-continue (Windows PowerShell / .NET send it).
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        c.write_all(b"POST /webhook HTTP/1.1\r\nX-Gotify-Key: 0123456789abcdef\r\nExpect: 100-continue\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\n") // gitleaks:allow (made-up test token)
            .await
            .unwrap();
        let mut interim = [0u8; 25];
        c.read_exact(&mut interim).await.unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        c.write_all(b"hello").await.unwrap();
        let mut out = String::new();
        let _ = c.read_to_string(&mut out).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        let st = sink.h.status();
        assert_eq!((st.received, st.refused), (2, 1), "{st:?}");
        // Five wrong tokens lock the address out: the next connection is closed unanswered.
        for _ in 0..5 {
            send("POST /nas HTTP/1.1\r\nAuthorization: Bearer nope\r\nContent-Length: 1\r\n\r\nx".into()).await;
        }
        let locked = send("GET /health HTTP/1.1\r\nX-Gotify-Key: 0123456789abcdef\r\n\r\n".into()).await; // gitleaks:allow (made-up test token)
        assert_eq!(locked, "", "locked out");
        task.abort();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
