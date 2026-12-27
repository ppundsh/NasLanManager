//! The notification model stored by the notification center.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Severity, ordered from least to most important (syslog-like).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Debug = 0,
    Info = 1,
    Notice = 2,
    Warning = 3,
    Error = 4,
    Critical = 5,
}

impl Severity {
    pub fn as_i64(self) -> i64 {
        self as i64
    }

    pub fn from_i64(v: i64) -> Self {
        match v {
            i64::MIN..=0 => Self::Debug,
            1 => Self::Info,
            2 => Self::Notice,
            3 => Self::Warning,
            4 => Self::Error,
            _ => Self::Critical,
        }
    }

    /// Maps a syslog severity (RFC 5424: 0 = emergency … 7 = debug).
    pub fn from_syslog(level: u8) -> Self {
        match level {
            0..=2 => Self::Critical,
            3 => Self::Error,
            4 => Self::Warning,
            5 => Self::Notice,
            6 => Self::Info,
            _ => Self::Debug,
        }
    }
}

/// Where a notification came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Smtp,
    Syslog,
    Snmp,
    Webhook,
    Nut,
    Nas,
    System,
}

impl Source {
    pub const ALL: [Source; 7] = [
        Self::Smtp,
        Self::Syslog,
        Self::Snmp,
        Self::Webhook,
        Self::Nut,
        Self::Nas,
        Self::System,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smtp => "smtp",
            Self::Syslog => "syslog",
            Self::Snmp => "snmp",
            Self::Webhook => "webhook",
            Self::Nut => "nut",
            Self::Nas => "nas",
            Self::System => "system",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Inbox or archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Folder {
    Inbox,
    Archived,
}

impl Folder {
    pub fn as_i64(self) -> i64 {
        match self {
            Self::Inbox => 0,
            Self::Archived => 1,
        }
    }

    pub fn from_i64(v: i64) -> Self {
        if v == 1 {
            Self::Archived
        } else {
            Self::Inbox
        }
    }
}

/// Upper bounds applied before anything is stored, so a misbehaving sender cannot grow the
/// database without limit.
pub const MAX_TITLE_CHARS: usize = 512;
pub const MAX_BODY_CHARS: usize = 64 * 1024;
pub const MAX_RAW_BYTES: usize = 256 * 1024;
pub const MAX_TAGS: usize = 16;
/// Longer keys are replaced by their hash: a sender chooses them (a Message-ID).
pub const MAX_KEY_BYTES: usize = 512;

/// A notification as produced by a receiver, before it is stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewNotification {
    pub source: Source,
    /// Sender address / host name as seen by the receiver.
    pub origin: String,
    pub severity: Severity,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    /// Original payload (e.g. the raw e-mail), truncated to [`MAX_RAW_BYTES`].
    pub raw: Option<Vec<u8>>,
    /// Same key within the dedupe window = same event.
    pub dedupe_key: Option<String>,
    /// Unix seconds.
    pub received_at: i64,
}

impl NewNotification {
    /// Applies the size limits and removes characters that could disguise text (every
    /// receiver's output passes through here).
    pub fn clamp(mut self) -> Self {
        self.title = truncate_chars(&sanitize(&self.title, false), MAX_TITLE_CHARS);
        self.body = truncate_chars(&sanitize(&self.body, true), MAX_BODY_CHARS);
        self.origin = truncate_chars(&sanitize(&self.origin, false), 255);
        self.tags.truncate(MAX_TAGS);
        for t in &mut self.tags {
            *t = truncate_chars(&sanitize(t, false), 64);
        }
        if let Some(raw) = &mut self.raw {
            raw.truncate(MAX_RAW_BYTES);
        }
        if let Some(key) = self.dedupe_key.as_mut().filter(|k| k.len() > MAX_KEY_BYTES) {
            *key = format!(
                "sha256:{}",
                crate::update_core::hex(&crate::update_core::sha256(key.as_bytes()))
            );
        }
        self
    }
}

/// A stored notification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notification {
    pub id: i64,
    pub received_at: i64,
    pub source: Source,
    pub origin: String,
    pub severity: Severity,
    pub title: String,
    pub body: String,
    /// `body` is only the beginning of the text: the list was too large to be sent whole. The
    /// notification asked for by its id has all of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub body_cut: bool,
    pub tags: Vec<String>,
    pub folder: Folder,
    pub read: bool,
    pub pinned: bool,
    /// When it was marked read (Unix seconds); drives auto-archiving.
    pub read_at: Option<i64>,
    /// When it was archived; drives auto-deletion.
    pub archived_at: Option<i64>,
    pub dedupe_key: Option<String>,
}

/// Filter for listing notifications (nlm-store `list_notifications`). Results are newest first; page with `before_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    pub folder: Option<Folder>,
    pub unread_only: bool,
    pub pinned_only: bool,
    pub min_severity: Option<Severity>,
    pub sources: Vec<Source>,
    /// Case-insensitive substring match on title and body.
    pub text: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub before_id: Option<i64>,
    pub limit: u32,
    /// Unread ones first (then newest first in each group). Not for paging with `before_id`.
    pub unread_first: bool,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            folder: Some(Folder::Inbox),
            unread_only: false,
            pinned_only: false,
            min_severity: None,
            sources: Vec::new(),
            text: None,
            since: None,
            until: None,
            before_id: None,
            unread_first: false,
            limit: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InsertOutcome {
    Inserted(i64),
    /// Same `dedupe_key` seen within the window: the existing row was bumped (and marked
    /// unread / moved back to the inbox).
    Merged(i64),
}

impl InsertOutcome {
    pub fn id(self) -> i64 {
        match self {
            Self::Inserted(id) | Self::Merged(id) => id,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub inbox: i64,
    pub unread: i64,
    pub archived: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionReport {
    pub archived: u64,
    pub deleted: u64,
}

/// Cuts at a character boundary.
/// Removes control characters (terminal escapes, NUL…) and bidirectional / invisible
/// formatting characters (U+202E "right-to-left override" can make "gpj.exe" read as
/// "exe.jpg"). `multiline` keeps line breaks and tabs; otherwise they become spaces.
pub fn sanitize(s: &str, multiline: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' | '\t' if multiline => out.push(c),
            '\r' if multiline => {}
            '\n' | '\t' | '\r' => out.push(' '),
            c if c.is_control() => {}
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{061C}' | '\u{FEFF}' => {}
            c => out.push(c),
        }
    }
    out
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_roundtrip() {
        for s in [
            Severity::Debug,
            Severity::Info,
            Severity::Notice,
            Severity::Warning,
            Severity::Error,
            Severity::Critical,
        ] {
            assert_eq!(Severity::from_i64(s.as_i64()), s);
        }
        assert_eq!(Severity::from_syslog(2), Severity::Critical);
        assert_eq!(Severity::from_syslog(4), Severity::Warning);
    }

    #[test]
    fn sanitizing() {
        assert_eq!(sanitize("a\u{1b}[31mred\u{0}\r\nb\tc", true), "a[31mred\nb\tc");
        assert_eq!(sanitize("line1\nline2", false), "line1 line2");
        assert_eq!(sanitize("invoice\u{202E}gpj.exe", false), "invoicegpj.exe");
        assert_eq!(sanitize("磁碟\u{200B}3", false), "磁碟3");
    }

    #[test]
    fn clamp_limits() {
        let n = NewNotification {
            source: Source::Smtp,
            origin: "x".into(),
            severity: Severity::Info,
            title: "磁".repeat(1000),
            body: String::new(),
            tags: (0..40).map(|i| i.to_string()).collect(),
            raw: Some(vec![0; MAX_RAW_BYTES + 10]),
            dedupe_key: Some("k".repeat(MAX_KEY_BYTES + 1)),
            received_at: 0,
        }
        .clamp();
        let key = n.dedupe_key.clone().unwrap();
        assert!(key.starts_with("sha256:") && key.len() == 71, "{key}");
        assert_eq!(n.clone().clamp().dedupe_key.unwrap(), key, "clamped once");
        assert_eq!(n.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(n.tags.len(), MAX_TAGS);
        assert_eq!(n.raw.unwrap().len(), MAX_RAW_BYTES);
    }
}
