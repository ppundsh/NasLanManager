//! State of the e-mail receiver (shown by the control center and `nlm-cli smtp`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum SmtpState {
    /// Switched off in the settings.
    #[default]
    Off,
    /// On, but the direct link is not managed by this software (mode off / ICS).
    NotManaged,
    /// Listening on `SmtpStatus::listen`.
    Listening,
    /// Cannot listen yet (e.g. the host address is not on the adapter); retried.
    Waiting(String),
    /// Logins are required but no password is stored.
    NeedsPassword,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SmtpStatus {
    pub state: SmtpState,
    /// "192.168.137.1:25" while listening (or the address it tries).
    pub listen: Option<String>,
    /// Messages received since the service started.
    pub received: u64,
    /// Unix seconds of the last message.
    pub last_received: Option<i64>,
    /// Last problem with a connection or a message (kept for display).
    pub last_error: Option<String>,
    /// A password for logins is stored.
    #[serde(default)]
    pub password_set: bool,
    /// The receivers' TLS certificate (when one exists).
    #[serde(default)]
    pub certificate: Option<CertInfo>,
    /// How the last TLS connection was made ("TLS 1.3 (rustls)", "legacy … (SChannel)").
    #[serde(default)]
    pub last_tls: Option<String>,
    /// Connections refused (not an allowed sender, MAC mismatch, locked out).
    #[serde(default)]
    pub refused: u64,
    #[serde(default)]
    pub last_refused: Option<String>,
}

/// The self-signed certificate of the receivers (SMTP and syslog over TLS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertInfo {
    pub subject: String,
    /// "RSA 2048" (old NAS firmware needs RSA). Older records (ECDSA) lack it: replaced.
    #[serde(default)]
    pub key: String,
    /// The host address it was made for (subject alternative name).
    pub host: String,
    /// Unix seconds.
    pub not_before: i64,
    pub not_after: i64,
    /// "AB:CD:…" SHA-256 of the DER certificate.
    pub fingerprint: String,
}

impl CertInfo {
    /// Renewed automatically this long before it expires.
    pub const RENEW_BEFORE_SECS: i64 = 30 * 86_400;
    /// Validity of a new certificate (the usual maximum for TLS server certificates).
    pub const VALID_SECS: i64 = 825 * 86_400;

    pub fn days_left(&self, now: i64) -> i64 {
        (self.not_after - now).div_euclid(86_400)
    }

    pub fn due(&self, now: i64) -> bool {
        self.not_after - now <= Self::RENEW_BEFORE_SECS
    }

    pub fn render(&self, now: i64) -> String {
        format!(
            "subject   {}\nhost      {}\nvalid     {} days left (until unix {})\nsha-256   {}\n",
            self.subject,
            self.host,
            self.days_left(now),
            self.not_after,
            self.fingerprint
        )
    }
}

impl SmtpStatus {
    /// Plain-text summary for the terminal; times relative to `now` (unix seconds).
    pub fn render(&self, now: i64) -> String {
        let state = match &self.state {
            SmtpState::Off => "off".to_string(),
            SmtpState::NotManaged => "on, but the direct link is not managed (mode off / ICS)".to_string(),
            SmtpState::Listening => "listening".to_string(),
            SmtpState::Waiting(w) => format!("waiting: {w}"),
            SmtpState::NeedsPassword => "on, but logins are required and no password is set".to_string(),
        };
        let mut o = format!("state     {state}\n");
        if let Some(l) = &self.listen {
            o.push_str(&format!("listen    {l}\n"));
        }
        let last = self
            .last_received
            .map(|t| format!("{}s ago", (now - t).max(0)))
            .unwrap_or_else(|| "-".into());
        o.push_str(&format!("received  {}  last {last}\n", self.received));
        o.push_str(&format!(
            "password  {}\n",
            if self.password_set { "set" } else { "not set" }
        ));
        if let Some(t) = &self.last_tls {
            o.push_str(&format!("last tls  {t}\n"));
        }
        if let Some(c) = &self.certificate {
            o.push_str(&format!(
                "tls       SHA-256 {}, {} days left\n",
                c.fingerprint,
                c.days_left(now)
            ));
        }
        if self.refused > 0 {
            o.push_str(&format!(
                "refused   {}  last {}\n",
                self.refused,
                self.last_refused.as_deref().unwrap_or("-")
            ));
        }
        if let Some(e) = &self.last_error {
            o.push_str(&format!("error     {e}\n"));
        }
        o
    }
}

/// State of the syslog receiver (same states as the e-mail one, minus the password).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SyslogStatus {
    pub state: SmtpState,
    /// "192.168.137.1:514" while listening.
    pub listen: Option<String>,
    /// Messages stored as notifications since the service started.
    pub received: u64,
    /// Messages dropped: below the minimum severity, or over the rate limit.
    pub filtered: u64,
    pub rate_limited: u64,
    pub last_received: Option<i64>,
    #[serde(default)]
    pub refused: u64,
    #[serde(default)]
    pub last_refused: Option<String>,
    /// Listening with TLS (TCP only).
    #[serde(default)]
    pub tls: bool,
    /// UDP only (the SNMP receiver).
    #[serde(default)]
    pub udp_only: bool,
    /// The webhook token is stored (the webhook receiver only).
    #[serde(default)]
    pub token_set: Option<bool>,
    /// SNMPv3 state (the SNMP receiver only).
    #[serde(default)]
    pub v3: Option<SnmpV3Status>,
    /// This PC's clock as Windows Time last reported it (the time server only).
    #[serde(default)]
    pub clock: Option<crate::ntp::Clock>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SnmpV3Status {
    /// Empty: v3 is off.
    pub user: String,
    /// The v3 passwords are stored.
    pub auth_set: bool,
    pub priv_set: bool,
    /// Engine ID (hex) of the last authenticated sender.
    pub last_engine: Option<String>,
    /// Engine-discovery probes seen since the receiver started (answered or ignored).
    #[serde(default)]
    pub discovery: u64,
}

impl SyslogStatus {
    pub fn render(&self, now: i64) -> String {
        let state = match &self.state {
            SmtpState::Off => "off".to_string(),
            SmtpState::NotManaged => "on, but the direct link is not managed (mode off / ICS)".to_string(),
            SmtpState::Listening if self.token_set.is_some() && self.tls => "listening (HTTPS)".to_string(),
            SmtpState::Listening if self.token_set.is_some() => "listening (HTTP)".to_string(),
            SmtpState::Listening if self.tls => "listening (TLS over TCP)".to_string(),
            SmtpState::Listening if self.udp_only => "listening (UDP)".to_string(),
            SmtpState::Listening => "listening (UDP and TCP)".to_string(),
            SmtpState::Waiting(w) => format!("waiting: {w}"),
            SmtpState::NeedsPassword => "-".to_string(),
        };
        let mut o = format!("state     {state}\n");
        if let Some(l) = &self.listen {
            o.push_str(&format!("listen    {l}\n"));
        }
        let last = self
            .last_received
            .map(|t| format!("{}s ago", (now - t).max(0)))
            .unwrap_or_else(|| "-".into());
        o.push_str(&format!(
            "received  {}  below minimum {}  rate-limited {}  last {last}\n",
            self.received, self.filtered, self.rate_limited
        ));
        if self.refused > 0 {
            o.push_str(&format!(
                "refused   {}  last {}\n",
                self.refused,
                self.last_refused.as_deref().unwrap_or("-")
            ));
        }
        if let Some(t) = self.token_set {
            o.push_str(&format!("token     {}\n", if t { "set" } else { "NOT SET" }));
        }
        if let Some(v) = self.v3.as_ref().filter(|v| !v.user.is_empty()) {
            let set = |b: bool| if b { "set" } else { "NOT SET" };
            o.push_str(&format!(
                "v3 user   {}  auth password {}  privacy password {}  last engine {}  discovery probes {}\n",
                v.user,
                set(v.auth_set),
                set(v.priv_set),
                v.last_engine.as_deref().unwrap_or("-"),
                v.discovery
            ));
        }
        o
    }
}
