//! Forwarding (M5): channels (where notifications go: e-mail, Telegram, Discord, ntfy,
//! Pushover, a webhook) and rules (which notifications go where, and what else happens to
//! them). Platform-neutral: matching, validation and message text. Each channel's secret
//! (password, bot token, webhook URL, access token) is not part of the configuration: it lives
//! in the encrypted store as `forward.<channel id>`.

use crate::config::SmtpSecurity;
use crate::notification::{Notification, Severity, Source};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ForwardConfig {
    pub channels: Vec<Channel>,
    /// In order; a rule with `stop` ends the list for a notification it matched.
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Channel {
    /// 1–32 of [a-z0-9-]; the secret's name follows it.
    pub id: String,
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub kind: ChannelKind,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChannelKind {
    /// Secret: the login password (optional; no login without `username`).
    Email {
        host: String,
        port: u16,
        security: SmtpSecurity,
        #[serde(default)]
        username: String,
        from: String,
        to: Vec<String>,
        /// Check the server certificate (off for a home server with a self-signed one).
        #[serde(default = "yes")]
        verify_tls: bool,
    },
    /// Secret: the bot token.
    Telegram { chat_id: String },
    /// Secret: the webhook URL (it holds the token).
    Discord {},
    /// Secret: an access token (optional).
    Ntfy { server: String, topic: String },
    /// Secret: the application token.
    Pushover { user_key: String },
    /// JSON POST. Secret: a Bearer token (optional).
    Webhook { url: String },
}

impl ChannelKind {
    pub fn type_name(&self) -> &'static str {
        match self {
            ChannelKind::Email { .. } => "email",
            ChannelKind::Telegram { .. } => "telegram",
            ChannelKind::Discord {} => "discord",
            ChannelKind::Ntfy { .. } => "ntfy",
            ChannelKind::Pushover { .. } => "pushover",
            ChannelKind::Webhook { .. } => "webhook",
        }
    }

    /// Whether the channel cannot work without its secret.
    pub fn secret_required(&self) -> bool {
        matches!(
            self,
            ChannelKind::Telegram { .. } | ChannelKind::Discord {} | ChannelKind::Pushover { .. }
        ) || matches!(self, ChannelKind::Email { username, .. } if !username.is_empty())
    }
}

pub fn secret_name(channel_id: &str) -> String {
    format!("forward.{channel_id}")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub when: Match,
    #[serde(default)]
    pub then: Actions,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Match {
    /// Empty: any source.
    pub sources: Vec<Source>,
    pub min_severity: Severity,
    /// Any of these (case-insensitive, in title or body); empty: no condition.
    pub keywords: Vec<String>,
    /// None of these.
    pub exclude: Vec<String>,
    /// Part of the sender (address or host name); empty: any.
    pub origin: String,
    /// Local time window; None: always.
    pub hours: Option<Hours>,
}

impl Default for Match {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            // No condition: a new rule matches everything until narrowed.
            min_severity: Severity::Debug,
            keywords: Vec::new(),
            exclude: Vec::new(),
            origin: String::new(),
            hours: None,
        }
    }
}

/// From `from` to `to` (minutes after local midnight; `to` < `from` crosses midnight), on the
/// given weekdays (0 = Monday).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hours {
    pub from: u16,
    pub to: u16,
    #[serde(default = "every_day")]
    pub days: [bool; 7],
}

fn every_day() -> [bool; 7] {
    [true; 7]
}

impl Hours {
    /// `minute` after local midnight on `weekday` (0 = Monday).
    pub fn contains(&self, weekday: u8, minute: u16) -> bool {
        let d = weekday as usize % 7;
        if self.from == self.to {
            return self.days[d];
        }
        if self.from < self.to {
            self.days[d] && (self.from..self.to).contains(&minute)
        } else if minute >= self.from {
            self.days[d]
        } else {
            // After midnight: the window began the day before.
            self.days[(d + 6) % 7] && minute < self.to
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Actions {
    /// Channel ids.
    pub forward: Vec<String>,
    /// Desktop notification (toast) in the control center; off = only stored.
    pub toast: bool,
    pub mark_read: bool,
    pub archive: bool,
    /// No later rule applies.
    pub stop: bool,
}

impl Default for Actions {
    fn default() -> Self {
        Self {
            forward: Vec::new(),
            toast: true,
            mark_read: false,
            archive: false,
            stop: false,
        }
    }
}

/// Tag of notifications that came from this software's own forwarding (a channel pointing back
/// at a receiver): they are never forwarded again, so a rule cannot loop.
pub const FORWARDED_TAG: &str = "forwarded";

/// Tag that tells the control center not to show a toast.
pub const QUIET_TAG: &str = "quiet";

/// Local time for matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub weekday: u8,
    pub minute: u16,
}

impl Match {
    pub fn matches(&self, n: &Notification, at: LocalTime) -> bool {
        if n.severity < self.min_severity {
            return false;
        }
        if !self.sources.is_empty() && !self.sources.contains(&n.source) {
            return false;
        }
        let text = format!("{}\n{}", n.title, n.body).to_lowercase();
        let has = |k: &String| !k.trim().is_empty() && text.contains(&k.trim().to_lowercase());
        let keywords: Vec<&String> = self.keywords.iter().filter(|k| !k.trim().is_empty()).collect();
        if !keywords.is_empty() && !keywords.iter().any(|k| has(k)) {
            return false;
        }
        if self.exclude.iter().any(has) {
            return false;
        }
        let origin = self.origin.trim().to_lowercase();
        if !origin.is_empty() && !n.origin.to_lowercase().contains(&origin) {
            return false;
        }
        self.hours.is_none_or(|h| h.contains(at.weekday, at.minute))
    }
}

/// What the rules decided for one notification.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Decision {
    /// Channel ids, each once, in rule order.
    pub forward: Vec<String>,
    pub quiet: bool,
    pub mark_read: bool,
    pub archive: bool,
    /// Names of the rules that matched.
    pub matched: Vec<String>,
}

impl ForwardConfig {
    pub fn decide(&self, n: &Notification, at: LocalTime) -> Decision {
        let mut d = Decision::default();
        for r in self.rules.iter().filter(|r| r.enabled) {
            if !r.when.matches(n, at) {
                continue;
            }
            d.matched.push(r.name.clone());
            for c in &r.then.forward {
                if !d.forward.contains(c) && self.channels.iter().any(|ch| ch.id == *c && ch.enabled) {
                    d.forward.push(c.clone());
                }
            }
            d.quiet |= !r.then.toast;
            d.mark_read |= r.then.mark_read;
            d.archive |= r.then.archive;
            if r.then.stop {
                break;
            }
        }
        d
    }

    pub fn channel(&self, id: &str) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    /// Problems that make the configuration unusable (English, for errors).
    pub fn issues(&self) -> Vec<String> {
        let mut v = Vec::new();
        let id_ok = |s: &str| {
            (1..=32).contains(&s.len())
                && s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        };
        for (i, c) in self.channels.iter().enumerate() {
            let name = if c.name.is_empty() {
                c.id.as_str()
            } else {
                c.name.as_str()
            };
            if !id_ok(&c.id) {
                v.push(format!("channel {name}: bad id"));
            }
            if self.channels[..i].iter().any(|o| o.id == c.id) {
                v.push(format!("channel {name}: duplicate id"));
            }
            if let Some(e) = c.kind.issue() {
                v.push(format!("channel {name}: {e}"));
            }
        }
        for (i, r) in self.rules.iter().enumerate() {
            let name = if r.name.is_empty() {
                r.id.as_str()
            } else {
                r.name.as_str()
            };
            if !id_ok(&r.id) {
                v.push(format!("rule {name}: bad id"));
            }
            if self.rules[..i].iter().any(|o| o.id == r.id) {
                v.push(format!("rule {name}: duplicate id"));
            }
            for c in &r.then.forward {
                if self.channel(c).is_none() {
                    v.push(format!("rule {name}: unknown channel {c}"));
                }
            }
            if let Some(h) = r.when.hours {
                if h.from >= 1440 || h.to > 1440 {
                    v.push(format!("rule {name}: bad time window"));
                }
            }
        }
        v
    }
}

pub fn valid_email(s: &str) -> bool {
    let s = s.trim();
    match s.split_once('@') {
        Some((l, d)) => {
            !l.is_empty()
                && d.contains('.')
                && !d.starts_with('.')
                && !d.ends_with('.')
                && s.len() <= 254
                && !s
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || "<>,;\"()[]\\".contains(c))
                && !d.contains('@')
        }
        None => false,
    }
}

/// Host name or IP for a server field.
pub fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':')
}

/// An http(s) URL with a host.
pub fn valid_url(s: &str, https_only: bool) -> bool {
    let rest = match (s.strip_prefix("https://"), s.strip_prefix("http://")) {
        (Some(r), _) => r,
        (None, Some(r)) if !https_only => r,
        _ => return false,
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|x| x.1).unwrap_or(host);
    !host.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl ChannelKind {
    pub fn issue(&self) -> Option<&'static str> {
        match self {
            ChannelKind::Email {
                host, port, from, to, ..
            } => {
                if !valid_host(host) {
                    Some("server name is missing or invalid")
                } else if *port == 0 {
                    Some("port must be 1–65535")
                } else if !valid_email(from) {
                    Some("sender address is invalid")
                } else if to.is_empty() || !to.iter().all(|t| valid_email(t)) {
                    Some("recipient addresses are missing or invalid")
                } else {
                    None
                }
            }
            ChannelKind::Telegram { chat_id } => {
                let ok = !chat_id.is_empty()
                    && (chat_id.starts_with('@')
                        || chat_id.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()));
                (!ok).then_some("chat id must be a number or @channel")
            }
            ChannelKind::Discord {} => None,
            ChannelKind::Ntfy { server, topic } => {
                if !valid_url(server, false) {
                    Some("server must be an http(s) URL")
                } else if topic.is_empty()
                    || topic.len() > 64
                    || !topic.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    Some("topic: 1–64 of letters, digits, - and _")
                } else {
                    None
                }
            }
            ChannelKind::Pushover { user_key } => (user_key.len() != 30
                || !user_key.chars().all(|c| c.is_ascii_alphanumeric()))
            .then_some("user key must be 30 letters and digits"),
            ChannelKind::Webhook { url } => {
                (!valid_url(url, false)).then_some("URL must start with http:// or https://")
            }
        }
    }
}

/// The text of a forwarded message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outgoing {
    pub id: i64,
    pub received_at: i64,
    pub source: Source,
    pub origin: String,
    pub severity: Severity,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
}

impl Outgoing {
    pub fn from_notification(n: &Notification) -> Self {
        Self {
            id: n.id,
            received_at: n.received_at,
            source: n.source,
            origin: n.origin.clone(),
            severity: n.severity,
            title: n.title.clone(),
            body: n.body.clone(),
            tags: n.tags.clone(),
        }
    }

    pub fn severity_label(&self) -> &'static str {
        match self.severity {
            Severity::Debug => "Debug",
            Severity::Info => "Info",
            Severity::Notice => "Notice",
            Severity::Warning => "Warning",
            Severity::Error => "Error",
            Severity::Critical => "Critical",
        }
    }

    pub fn emoji(&self) -> &'static str {
        match self.severity {
            Severity::Debug | Severity::Info => "ℹ️",
            Severity::Notice => "🔵",
            Severity::Warning => "⚠️",
            Severity::Error => "🔴",
            Severity::Critical => "🚨",
        }
    }

    /// "[Warning] title".
    pub fn subject(&self) -> String {
        format!("[{}] {}", self.severity_label(), self.title)
    }

    /// The body, cut to `max` characters, then "— origin · source".
    pub fn text(&self, max: usize) -> String {
        let footer = format!("\n\n— {} · {}", self.origin, self.source);
        let room = max.saturating_sub(footer.chars().count() + 1);
        let mut body: String = self.body.chars().take(room).collect();
        if self.body.chars().count() > room {
            body.push('…');
        }
        format!("{}{footer}", body.trim_end())
    }

    /// Title line and text in one (chat services).
    pub fn chat(&self, max: usize) -> String {
        let head = format!("{} {}", self.emoji(), self.subject());
        let head: String = head.chars().take(max / 2).collect();
        format!("{head}\n{}", self.text(max.saturating_sub(head.chars().count() + 1)))
    }

    /// A test message for a channel.
    pub fn test(now: i64) -> Self {
        Self {
            id: 0,
            received_at: now,
            source: Source::System,
            origin: "NasLanManager".into(),
            severity: Severity::Info,
            title: "NasLanManager test message".into(),
            body: "This channel works. / 此通道設定正確。".into(),
            tags: vec!["test".into()],
        }
    }
}

/// Status of one channel's deliveries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ChannelStatus {
    pub id: String,
    pub pending: u64,
    pub sent: u64,
    pub failed: u64,
    pub last_sent: Option<i64>,
    pub last_error: Option<String>,
    pub secret_set: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ForwardStatus {
    pub channels: Vec<ChannelStatus>,
}

impl ForwardStatus {
    pub fn render(&self, now: i64) -> String {
        if self.channels.is_empty() {
            return "no channels\n".into();
        }
        let mut o = String::new();
        for c in &self.channels {
            let last = c
                .last_sent
                .map(|t| format!("{}s ago", (now - t).max(0)))
                .unwrap_or_else(|| "-".into());
            o.push_str(&format!(
                "{:<16} pending {}  sent {}  failed {}  last sent {last}  secret {}\n",
                c.id,
                c.pending,
                c.sent,
                c.failed,
                if c.secret_set { "set" } else { "-" }
            ));
            if let Some(e) = &c.last_error {
                o.push_str(&format!("{:<16} last error: {e}\n", ""));
            }
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::Folder;

    fn n(source: Source, severity: Severity, title: &str, origin: &str) -> Notification {
        Notification {
            id: 1,
            received_at: 0,
            source,
            origin: origin.into(),
            severity,
            title: title.into(),
            body: "body text".into(),
            body_cut: false,
            tags: vec![],
            folder: Folder::Inbox,
            read: false,
            pinned: false,
            read_at: None,
            archived_at: None,
            dedupe_key: None,
        }
    }

    fn rule(id: &str, when: Match, then: Actions) -> Rule {
        Rule {
            id: id.into(),
            name: id.into(),
            enabled: true,
            when,
            then,
        }
    }

    const NOON: LocalTime = LocalTime {
        weekday: 2,
        minute: 720,
    };

    #[test]
    fn matching_and_decisions() {
        let cfg = ForwardConfig {
            channels: vec![
                Channel {
                    id: "tg".into(),
                    name: "Telegram".into(),
                    enabled: true,
                    kind: ChannelKind::Telegram { chat_id: "123".into() },
                },
                Channel {
                    id: "mail".into(),
                    name: "Mail".into(),
                    enabled: false,
                    kind: ChannelKind::Telegram { chat_id: "1".into() },
                },
            ],
            rules: vec![
                rule(
                    "backup-noise",
                    Match {
                        keywords: vec!["backup".into()],
                        min_severity: Severity::Debug,
                        ..Default::default()
                    },
                    Actions {
                        toast: false,
                        mark_read: true,
                        stop: true,
                        ..Default::default()
                    },
                ),
                rule(
                    "errors",
                    Match {
                        min_severity: Severity::Error,
                        exclude: vec!["test".into()],
                        ..Default::default()
                    },
                    Actions {
                        forward: vec!["tg".into(), "mail".into(), "tg".into()],
                        ..Default::default()
                    },
                ),
            ],
        };
        assert!(cfg.issues().is_empty(), "{:?}", cfg.issues());
        let d = cfg.decide(&n(Source::Smtp, Severity::Error, "Disk failed", "nas"), NOON);
        assert_eq!(d.forward, ["tg"], "disabled channel skipped, no duplicates");
        assert!(!d.quiet && !d.mark_read);
        let d = cfg.decide(&n(Source::Smtp, Severity::Critical, "Backup job failed", "nas"), NOON);
        assert!(
            d.forward.is_empty() && d.quiet && d.mark_read,
            "stopped by the first rule"
        );
        let d = cfg.decide(&n(Source::Smtp, Severity::Error, "TEST message", "nas"), NOON);
        assert!(d.forward.is_empty(), "excluded word");
        let d = cfg.decide(&n(Source::Smtp, Severity::Warning, "Disk hot", "nas"), NOON);
        assert!(d.matched.is_empty());
        let m = Match {
            sources: vec![Source::Snmp],
            origin: "192.168.137.92".into(),
            min_severity: Severity::Debug,
            ..Default::default()
        };
        assert!(m.matches(&n(Source::Snmp, Severity::Info, "x", "TS-453 (192.168.137.92)"), NOON));
        assert!(!m.matches(&n(Source::Syslog, Severity::Info, "x", "192.168.137.92"), NOON));
        assert!(!m.matches(&n(Source::Snmp, Severity::Info, "x", "10.0.0.1"), NOON));
    }

    #[test]
    fn hours() {
        // 22:00–07:00 on weekdays.
        let mut days = [true; 7];
        days[5] = false;
        days[6] = false;
        let h = Hours {
            from: 1320,
            to: 420,
            days,
        };
        assert!(h.contains(0, 1400), "Monday 23:20");
        assert!(h.contains(1, 60), "Tuesday 01:00 (window began Monday)");
        assert!(!h.contains(1, 600), "Tuesday 10:00");
        assert!(!h.contains(5, 1400), "Saturday night");
        assert!(h.contains(5, 60), "Saturday 01:00 (began Friday)");
        assert!(!h.contains(6, 60), "Sunday 01:00 (Saturday off)");
        let day = Hours {
            from: 540,
            to: 1080,
            days: [true; 7],
        };
        assert!(day.contains(3, 540) && !day.contains(3, 1080));
        let all = Hours { from: 0, to: 0, days };
        assert!(all.contains(0, 5) && !all.contains(6, 5));
    }

    #[test]
    fn validation_and_text() {
        let bad = ForwardConfig {
            channels: vec![Channel {
                id: "Bad Id".into(),
                name: "x".into(),
                enabled: true,
                kind: ChannelKind::Email {
                    host: "smtp.example.com".into(),
                    port: 587,
                    security: SmtpSecurity::StartTls,
                    username: String::new(),
                    from: "nas@example.com".into(),
                    to: vec!["not-an-address".into()],
                    verify_tls: true,
                },
            }],
            rules: vec![rule(
                "r",
                Match::default(),
                Actions {
                    forward: vec!["missing".into()],
                    ..Default::default()
                },
            )],
        };
        let issues = bad.issues();
        assert_eq!(issues.len(), 3, "{issues:?}");
        assert!(valid_email("a.b@example.co") && !valid_email("a@b") && !valid_email("a b@c.d"));
        assert!(
            valid_url("https://ntfy.sh", true)
                && !valid_url("http://x", true)
                && valid_url("http://10.0.0.2:8080/x", false)
        );
        assert!(ChannelKind::Pushover {
            user_key: "u".repeat(30)
        }
        .issue()
        .is_none());
        let o = Outgoing {
            id: 3,
            received_at: 0,
            source: Source::Smtp,
            origin: "nas".into(),
            severity: Severity::Error,
            title: "Disk".into(),
            body: "x".repeat(100),
            tags: vec![],
        };
        let t = o.chat(60);
        assert!(t.chars().count() <= 60, "{}", t.chars().count());
        assert!(t.starts_with("🔴 [Error] Disk\n") && t.contains('…') && t.ends_with("— nas · smtp"));
        // Round trip of the JSON form.
        let s = serde_json::to_string(&bad).unwrap();
        assert!(s.contains("\"type\":\"email\""));
        assert_eq!(serde_json::from_str::<ForwardConfig>(&s).unwrap(), bad);
    }
}
