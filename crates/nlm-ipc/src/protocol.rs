use nlm_core::config::AppConfig;
use nlm_core::config::RetentionPolicy;
use nlm_core::net::{DhcpStatus, NetworkReport};
use nlm_core::netplan::Journal;
use nlm_core::notification::{Counts, Notification, Query, RetentionReport, Severity};
use nlm_core::smtp::{CertInfo, SmtpStatus, SyslogStatus};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Bumped on incompatible protocol changes; checked in [`Request::Hello`].
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientFrame {
    pub id: u64,
    pub body: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ServerFrame {
    Reply { id: u64, body: Response },
    Event(Event),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
// SetConfig carries the whole configuration; requests are short-lived.
#[allow(clippy::large_enum_variant)]
pub enum Request {
    Hello {
        client: String,
        protocol: u32,
    },
    Status,
    Counts,
    List(Query),
    Get {
        id: i64,
    },
    GetRaw {
        id: i64,
    },
    SetRead {
        ids: Vec<i64>,
        read: bool,
    },
    MarkAllRead,
    SetPinned {
        ids: Vec<i64>,
        pinned: bool,
    },
    Archive {
        ids: Vec<i64>,
    },
    Unarchive {
        ids: Vec<i64>,
    },
    Delete {
        ids: Vec<i64>,
    },
    /// Archive every inbox notification matching the query (the inbox's current filter).
    ArchiveMatching(Query),
    /// What the network protection found and holds (pinned entries, counters).
    GuardStatus,
    /// Delete every notification matching the query, except pinned ones.
    DeleteMatching(Query),
    ApplyRetention,
    GetConfig,
    /// Replaces the whole configuration. Administrators only.
    SetConfig(AppConfig),
    /// [`Request::SetConfig`] together with the NAS / UPS credentials and the secrets of the
    /// forwarding channels entered for the addresses in it: both take effect at once, so
    /// neither the new credentials reach the old address nor the old ones the new address.
    /// Refused settings change no credential.
    /// Administrators only.
    SetConfigWithCredentials {
        config: AppConfig,
        credentials: DeviceCredentials,
    },
    /// Replaces only the notification retention policy. Any interactive user may do this,
    /// since every such user can already archive and delete notifications.
    SetRetention(RetentionPolicy),
    /// Creates a local test notification. Administrators only.
    Inject(TestNotification),
    /// State of the DHCP server for the direct link.
    DhcpStatus,
    /// Changes the network to the configured mode (ICS, static address, firewall rule,
    /// NetNat). Administrators only. Saving the configuration alone never does this.
    ApplyNetwork,
    /// Sets the mode to off and undoes every network change of this software. Administrators.
    RevertNetwork,
    /// What this software has changed on the network.
    NetworkJournal,
    /// Read-only view of adapters, ICS, UDP 67 owners, NetNat and neighbors (as seen by the
    /// service, which can read everything).
    NetworkReport,
    /// State of the e-mail receiver.
    SmtpStatus,
    /// Store (Some) or clear (None) the receiver's login password (encrypted store).
    SetSmtpPassword(Option<String>),
    /// Store, clear or keep the SNMPv3 user's passwords (encrypted store; at least 8
    /// characters).
    SetSnmpPasswords(SnmpPasswords),
    /// State of the syslog receiver.
    SyslogStatus,
    /// State of the SNMP trap receiver.
    SnmpStatus,
    /// State of the webhook receiver.
    WebhookStatus,
    /// State of the time server (NTP).
    NtpStatus,
    /// Delivery counts of the forwarding channels.
    ForwardStatus,
    /// UPS state (NUT).
    UpsStatus,
    /// Connect with these settings (password None = the stored one), check the login and
    /// list the server's UPS names.
    UpsTest {
        host: String,
        port: u16,
        ups: String,
        username: String,
        password: Option<String>,
    },
    /// Hosts answering on the NUT port in prefix.1–254 ("192.168.137").
    UpsScan(String),
    /// Instant commands the configured UPS offers.
    UpsCommands,
    /// Run an instant command (INSTCMD). Administrators only.
    UpsRun(String),
    /// Let the process `pid` (the control center) run UPS instant commands without being
    /// elevated, for a while (renewed on use): one UAC prompt instead of one per command.
    GrantUpsCommands {
        pid: u32,
    },
    /// History of the last `hours` (at most `max` samples) and its statistics.
    UpsHistory {
        hours: u32,
        max: u32,
    },
    /// History between two times (unix seconds; a zoomed chart), at most `max` samples, and
    /// its statistics.
    UpsHistoryRange {
        from: i64,
        to: i64,
        max: u32,
    },
    /// Cancel the low-battery countdown (any interactive user: it only keeps the PC on).
    CancelShutdown,
    /// Run the configured action now instead of waiting for the countdown (any interactive
    /// user, like [`Request::CancelShutdown`]). An error, and nothing happens, unless a
    /// countdown is running; the service decides which action it is.
    ShutdownNow,
    /// Forget the runtime learned from discharges (new battery). Administrators only: it
    /// changes when the PC shuts down.
    ResetUpsCalibration,
    /// Forget the SNMPv3 senders' engine boots / time and seen digests (a NAS reset made its
    /// boots go back). Administrators only: it reopens the replay window once.
    ResetSnmpState,
    /// Store (Some) or clear (None) the NUT password. Administrators only.
    SetUpsPassword(Option<String>),
    /// Latest release of the configured repository.
    UpdateCheck,
    /// Download and verify the installer; answers its path (the control center starts it).
    UpdateDownload,
    /// NAS status as last read.
    NasStatus,
    /// Read the NAS now.
    NasRefresh,
    /// Log in with these settings (user name / password None = the stored one) and read once.
    NasTest {
        url: String,
        username: Option<String>,
        password: Option<String>,
        verify_tls: bool,
    },
    /// Store (Some) or clear (None) the NAS password. Administrators only.
    SetNasPassword(Option<String>),
    /// Store (Some) or clear (None) the NAS user name (as sensitive as the password: it is
    /// never sent back and never in the configuration file). Administrators only.
    SetNasUsername(Option<String>),
    /// Log in with the stored account and save the answers of a fixed list of read-only NAS
    /// requests to the log folder (for adding more NAS details). Administrators only.
    NasProbe,
    /// Send a test message through a saved channel now.
    TestChannel(String),
    /// Sends a test message through a channel as edited (not saved yet). `secret`: typed in
    /// the editor; None = the stored one, used only when the channel's destination is the
    /// saved one (a stored token never goes to a destination someone else typed).
    TestChannelDraft {
        channel: nlm_core::forward::Channel,
        secret: Option<String>,
    },
    /// Failed deliveries (of one channel, or all) go back into the queue.
    RetryDeliveries(Option<String>),
    /// Store (Some) or clear (None) a channel's secret (password, token, webhook URL).
    /// Administrators only.
    SetChannelSecret {
        channel: String,
        secret: Option<String>,
    },
    /// Store (Some) or clear (None) the webhook token (encrypted store; 16+ printable
    /// characters). Administrators only.
    SetWebhookToken(Option<String>),
    /// The receivers' TLS certificate.
    Certificate,
    /// Replace the receivers' TLS certificate now.
    RenewCertificate,
    /// Start receiving [`Event`]s on this connection.
    Subscribe,
}

/// What a request does to one stored credential.
#[derive(Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretChange {
    /// Left as it is (a NAS / UPS one is deleted like before when its address changes).
    #[default]
    Keep,
    Clear,
    Set(String),
}

/// Never the value: requests are printed in tests and may end up in a log.
impl std::fmt::Debug for SecretChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Keep => "Keep",
            Self::Clear => "Clear",
            Self::Set(_) => "Set(…)",
        })
    }
}

/// Some(Some) set, Some(None) clear, None keep.
impl From<Option<Option<String>>> for SecretChange {
    fn from(v: Option<Option<String>>) -> Self {
        match v {
            None => Self::Keep,
            Some(None) => Self::Clear,
            Some(Some(v)) => Self::Set(v),
        }
    }
}

/// The credentials of [`Request::SetConfigWithCredentials`]. A missing field is kept. What is
/// not understood is refused with a fixed text: serde's own messages quote the value, and a
/// client's bad frame is logged.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "serde_json::Value")]
pub struct DeviceCredentials {
    pub nas_username: SecretChange,
    pub nas_password: SecretChange,
    pub ups_password: SecretChange,
    /// Secrets of forwarding channels, by channel id. A channel that is not named keeps its
    /// own. Left out when empty: a service from before this field then still takes the
    /// request, and refuses it otherwise.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, SecretChange>,
}

impl TryFrom<serde_json::Value> for DeviceCredentials {
    type Error = &'static str;

    fn try_from(v: serde_json::Value) -> Result<Self, Self::Error> {
        use serde_json::Value;
        let Value::Object(mut fields) = v else {
            return Err("credentials: not an object");
        };
        let change = |v| match v {
            None => Ok(SecretChange::Keep),
            Some(Value::String(s)) if s == "keep" => Ok(SecretChange::Keep),
            Some(Value::String(s)) if s == "clear" => Ok(SecretChange::Clear),
            Some(Value::Object(mut o)) if o.len() == 1 => match o.remove("set") {
                Some(Value::String(s)) => Ok(SecretChange::Set(s)),
                _ => Err("credentials: not a change"),
            },
            Some(_) => Err("credentials: not a change"),
        };
        let channels = match fields.remove("channels") {
            None => BTreeMap::new(),
            Some(Value::Object(o)) => o
                .into_iter()
                .map(|(id, v)| Ok((id, change(Some(v))?)))
                .collect::<Result<_, Self::Error>>()?,
            Some(_) => return Err("credentials: channels is not an object"),
        };
        let c = Self {
            nas_username: change(fields.remove("nas_username"))?,
            nas_password: change(fields.remove("nas_password"))?,
            ups_password: change(fields.remove("ups_password"))?,
            channels,
        };
        match fields.is_empty() {
            true => Ok(c),
            false => Err("credentials: unknown field"),
        }
    }
}

impl DeviceCredentials {
    /// Longest password accepted, in bytes.
    pub const MAX_PASSWORD: usize = 1024;
    /// Longest secret of a forwarding channel accepted, in bytes (a webhook URL, a token).
    pub const MAX_CHANNEL_SECRET: usize = 2048;

    /// As they are to be stored: the user name trimmed, empty ones cleared. An error (without
    /// the value) for what no NAS, NUT server or forwarding channel takes.
    pub fn checked(self) -> Result<Self, &'static str> {
        let filled = |c: SecretChange| match c {
            SecretChange::Set(v) if v.is_empty() => SecretChange::Clear,
            c => c,
        };
        let c = Self {
            nas_username: filled(match self.nas_username {
                SecretChange::Set(u) => SecretChange::Set(u.trim().to_string()),
                c => c,
            }),
            nas_password: filled(self.nas_password),
            ups_password: filled(self.ups_password),
            channels: self.channels.into_iter().map(|(id, c)| (id, filled(c))).collect(),
        };
        if let SecretChange::Set(u) = &c.nas_username {
            if let Some(e) = nlm_core::nas::username_issue(u) {
                return Err(e);
            }
        }
        for (p, e) in [
            (
                &c.nas_password,
                "NAS: the password is too long or has control characters",
            ),
            (
                &c.ups_password,
                "UPS: the password is too long or has control characters",
            ),
        ] {
            if matches!(p, SecretChange::Set(p) if p.len() > Self::MAX_PASSWORD || p.chars().any(char::is_control)) {
                return Err(e);
            }
        }
        for (id, change) in &c.channels {
            // As the configuration has them.
            let id_ok = (1..=32).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !id_ok {
                return Err("forwarding: bad channel id");
            }
            if matches!(change, SecretChange::Set(s) if s.len() > Self::MAX_CHANNEL_SECRET || s.chars().any(char::is_control))
            {
                return Err("forwarding: the secret is too long or has control characters");
            }
        }
        Ok(c)
    }
}

/// The passwords of [`Request::SetSnmpPasswords`]. On the wire a string sets, whatever it
/// says, and `null` or a missing field keeps, as in former versions. Clearing is
/// `{"clear":true}`, which an older service refuses instead of answering "done". Hence not the
/// form of [`DeviceCredentials`], where the string "clear" clears. What is not understood is
/// refused with a fixed text, as there.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "serde_json::Value", into = "serde_json::Value")]
pub struct SnmpPasswords {
    pub auth: SecretChange,
    pub privacy: SecretChange,
}

impl From<SnmpPasswords> for serde_json::Value {
    fn from(p: SnmpPasswords) -> Self {
        let change = |c| match c {
            SecretChange::Keep => Self::Null,
            SecretChange::Clear => serde_json::json!({ "clear": true }),
            SecretChange::Set(v) => Self::String(v),
        };
        serde_json::json!({ "auth": change(p.auth), "privacy": change(p.privacy) })
    }
}

impl TryFrom<serde_json::Value> for SnmpPasswords {
    type Error = &'static str;

    fn try_from(v: serde_json::Value) -> Result<Self, Self::Error> {
        use serde_json::Value;
        let Value::Object(mut fields) = v else {
            return Err("SNMPv3 passwords: not an object");
        };
        let mut change = |name: &str| match fields.remove(name) {
            None | Some(Value::Null) => Ok(SecretChange::Keep),
            Some(Value::String(s)) => Ok(SecretChange::Set(s)),
            Some(Value::Object(o)) if o.len() == 1 && o.get("clear") == Some(&Value::Bool(true)) => {
                Ok(SecretChange::Clear)
            }
            Some(_) => Err("SNMPv3 passwords: not a change"),
        };
        let p = Self {
            auth: change("auth")?,
            privacy: change("privacy")?,
        };
        match fields.is_empty() {
            true => Ok(p),
            false => Err("SNMPv3 passwords: unknown field"),
        }
    }
}

impl Request {
    /// Admin requests that a process granted with [`Request::GrantUpsCommands`] may send.
    pub fn grantable(&self) -> bool {
        // Commands that can cut the PC's power always need an elevated caller: a process
        // that got into the control center during a grant must not switch the UPS off.
        matches!(self, Request::UpsRun(c) if !nlm_core::ups::affects_output(c))
    }

    /// Requests that change service configuration or create data need an elevated
    /// (administrator) client; everything about reading and managing notifications does not.
    /// Requests that make the service contact another machine, which any local user may ask
    /// for: rate-limited for non-administrators.
    /// Whether an outbound request (a test or a search) names this PC itself (loopback,
    /// "localhost", the unspecified address). Refused for non-administrators: the service
    /// runs as SYSTEM and must not be a way to reach local-only services. Non-canonical
    /// numeric hosts are refused too. Names that only resolve to loopback through DNS are not
    /// caught here.
    pub fn targets_this_pc(&self) -> bool {
        fn host_of(url: &str) -> &str {
            let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
            let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
            let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
            if let Some(v6) = auth.strip_prefix('[') {
                return v6.split(']').next().unwrap_or("");
            }
            auth.rsplit_once(':').map_or(auth, |(h, _)| h)
        }
        fn local(host: &str) -> bool {
            let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
            // An IPv6 address may come in brackets and with a scope ("[::1%1]"); both are
            // accepted when connecting, neither changes which machine it is.
            let h = h.strip_prefix('[').map_or(&*h, |v6| v6.split(']').next().unwrap_or(""));
            let h = h.split('%').next().unwrap_or("");
            // The names Windows takes for loopback, and this PC's own ([`is_own_name`]).
            // Others that lead here (its full DNS name, an entry in the hosts file) are not
            // known without resolving them.
            if matches!(h, "localhost" | "loopback" | "localhost.localdomain") || h.ends_with(".localhost") {
                return true;
            }
            if is_own_name(h, &own_names()) {
                return true;
            }
            match h.parse::<std::net::IpAddr>() {
                Ok(ip) => {
                    let ip = ip.to_canonical();
                    ip.is_loopback() || ip.is_unspecified()
                }
                // Not a canonical address but number-like ("127.1", "2130706433",
                // "0x7f000001", "127.00.0.1"): the Windows resolver reads these as IPv4
                // addresses, so they are refused rather than guessed at.
                Err(_) => {
                    h.starts_with(|c: char| c.is_ascii_digit())
                        && h.split('.').all(|p| {
                            !p.is_empty()
                                && (p.bytes().all(|c| c.is_ascii_digit())
                                    || p.strip_prefix("0x")
                                        .is_some_and(|x| x.bytes().all(|c| c.is_ascii_hexdigit())))
                        })
                }
            }
        }
        use nlm_core::forward::ChannelKind;
        match self {
            Request::NasTest { url, .. } => local(host_of(url)),
            Request::UpsTest { host, .. } => local(host),
            // A prefix such as "127.0.0" (the scan adds .1–.254).
            Request::UpsScan(prefix) => local(&format!("{}.1", prefix.trim().trim_end_matches('.'))),
            Request::TestChannelDraft { channel, .. } => match &channel.kind {
                ChannelKind::Email { host, .. } => local(host),
                ChannelKind::Ntfy { server, .. } => local(host_of(server)),
                ChannelKind::Webhook { url } => local(host_of(url)),
                _ => false,
            },
            _ => false,
        }
    }

    pub fn outbound_kind(&self) -> Option<&'static str> {
        Some(match self {
            Request::TestChannel(_) | Request::TestChannelDraft { .. } => "channel test",
            Request::NasTest { .. } => "NAS test",
            Request::UpsTest { .. } => "UPS test",
            Request::UpsScan(_) => "UPS search",
            Request::UpdateCheck | Request::UpdateDownload => "update",
            _ => return None,
        })
    }

    pub fn requires_admin(&self) -> bool {
        matches!(
            self,
            Request::SetConfig(_)
                | Request::SetConfigWithCredentials { .. }
                | Request::Inject(_)
                | Request::ApplyNetwork
                | Request::RevertNetwork
                | Request::SetSmtpPassword(_)
                | Request::SetSnmpPasswords(_)
                | Request::SetWebhookToken(_)
                | Request::SetChannelSecret { .. }
                | Request::UpsRun(_)
                | Request::GrantUpsCommands { .. }
                | Request::SetUpsPassword(_)
                | Request::ResetUpsCalibration
                | Request::ResetSnmpState
                | Request::SetNasPassword(_)
                | Request::SetNasUsername(_)
                | Request::NasProbe
                | Request::RenewCertificate
        )
    }
}

/// Whether `host` is one of `own`, also as "name.local".
fn is_own_name(host: &str, own: &[String]) -> bool {
    let host = host.strip_suffix(".local").unwrap_or(host);
    !host.is_empty() && own.iter().any(|name| host.eq_ignore_ascii_case(name))
}

/// The names of this PC: the NetBIOS one, cut after 15 characters, and the DNS host name.
fn own_names() -> Vec<String> {
    let mut names: Vec<String> = std::env::var("COMPUTERNAME").into_iter().collect();
    #[cfg(windows)]
    names.extend(dns_host_name());
    names
}

/// The DNS host name of this PC, without its domain.
#[cfg(windows)]
fn dns_host_name() -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
    let mut name = [0u16; 256];
    let mut len = name.len() as u32;
    // SAFETY: `len` is the size of `name`, which outlives the call; on success it becomes the
    // length without the terminating null.
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, name.as_mut_ptr(), &mut len) };
    let name = String::from_utf16_lossy(name.get(..len as usize)?);
    (ok != 0 && !name.is_empty()).then_some(name)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestNotification {
    pub title: String,
    pub body: String,
    pub severity: Severity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Response {
    Guard(Box<nlm_core::guard::GuardStatus>),
    Hello {
        server: String,
        protocol: u32,
    },
    Status(ServiceStatus),
    Counts(Counts),
    Notifications(Vec<Notification>),
    Notification(Option<Notification>),
    Raw(Option<Vec<u8>>),
    /// Number of rows changed.
    Affected(u64),
    Retention(RetentionReport),
    Config(AppConfig),
    Dhcp(DhcpStatus),
    /// Steps done by ApplyNetwork / RevertNetwork ("+ …" added, "- …" undone).
    NetworkChanges(Vec<String>),
    Journal(Journal),
    NetReport(NetworkReport),
    Smtp(SmtpStatus),
    Syslog(SyslogStatus),
    Snmp(SyslogStatus),
    Webhook(SyslogStatus),
    Ntp(SyslogStatus),
    Forward(nlm_core::forward::ForwardStatus),
    Ups(Box<nlm_core::ups::UpsStatus>),
    Nas(Box<nlm_core::nas::NasStatus>),
    Update(nlm_core::update::UpdateInfo),
    /// Path of a verified installer.
    UpdateReady(String),
    /// UPS names, hosts or commands.
    Names(Vec<String>),
    UpsHistory {
        samples: Vec<nlm_core::ups::UpsSample>,
        stats: nlm_core::ups::UpsStats,
    },
    Certificate(Option<CertInfo>),
    Ok,
    Error {
        code: ErrorCode,
        message: String,
    },
}

impl Response {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    Forbidden,
    Incompatible,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub version: String,
    pub protocol: u32,
    /// Unix seconds.
    pub started_at: i64,
    pub data_dir: String,
    pub counts: Counts,
    pub network_mode: nlm_core::config::NetworkMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "e", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// A new notification was stored (or a duplicate brought back to the inbox).
    Notification(Notification),
    Counts(Counts),
    /// The DHCP server's state, leases or warnings changed.
    Dhcp(DhcpStatus),
    /// The e-mail receiver's state changed or a message arrived.
    Smtp(SmtpStatus),
    Syslog(SyslogStatus),
    Snmp(SyslogStatus),
    Webhook(SyslogStatus),
    /// The time server's state or counters changed.
    Ntp(SyslogStatus),
    /// Delivery counts changed.
    Forward(nlm_core::forward::ForwardStatus),
    /// UPS values, link or countdown changed.
    Ups(Box<nlm_core::ups::UpsStatus>),
    /// NAS status read.
    Nas(Box<nlm_core::nas::NasStatus>),
}

#[cfg(test)]
mod tests {
    use super::{ClientFrame, DeviceCredentials, Request, SecretChange, SnmpPasswords};

    fn set(v: &str) -> SecretChange {
        SecretChange::Set(v.into())
    }

    /// Settings with credentials need what settings or credentials alone need.
    #[test]
    fn settings_with_credentials_need_an_administrator() {
        let r = Request::SetConfigWithCredentials {
            config: Default::default(),
            credentials: Default::default(),
        };
        assert!(r.requires_admin() && !r.grantable());
    }

    #[test]
    fn credentials_on_the_wire() {
        let credentials = DeviceCredentials {
            nas_username: set("user-1f"),
            nas_password: SecretChange::Clear,
            ups_password: SecretChange::Keep,
            ..Default::default()
        };
        let j = serde_json::to_string(&credentials).unwrap();
        assert_eq!(
            j,
            r#"{"nas_username":{"set":"user-1f"},"nas_password":"clear","ups_password":"keep"}"#
        );
        assert_eq!(serde_json::from_str::<DeviceCredentials>(&j).unwrap(), credentials);
        let frame = serde_json::to_string(&ClientFrame {
            id: 1,
            body: Request::SetConfigWithCredentials {
                config: Default::default(),
                credentials: credentials.clone(),
            },
        })
        .unwrap();
        let back: ClientFrame = serde_json::from_str(&frame).unwrap();
        assert!(matches!(back.body, Request::SetConfigWithCredentials { credentials: c, .. } if c == credentials));
        // A field left out is kept, never cleared.
        assert_eq!(
            serde_json::from_str::<DeviceCredentials>("{}").unwrap(),
            Default::default()
        );
        assert_eq!(SecretChange::from(None), SecretChange::Keep);
        assert_eq!(SecretChange::from(Some(None)), SecretChange::Clear);
        assert_eq!(SecretChange::from(Some(Some("x".into()))), set("x"));
    }

    /// Neither `Debug` nor the error of a malformed request (which is logged) has a value.
    #[test]
    fn credentials_are_never_printed() {
        let r = Request::SetConfigWithCredentials {
            config: Default::default(),
            credentials: DeviceCredentials {
                nas_username: set("hidden-1"),
                nas_password: set("hidden-2"),
                ups_password: set("hidden-3"),
                channels: [("tg".to_string(), set("hidden-4"))].into(),
            },
        };
        let shown = format!("{r:?} {r:#?}");
        assert!(!shown.contains("hidden") && shown.contains("Set(…)"), "{shown}");

        let config = serde_json::to_string(&nlm_core::config::AppConfig::default()).unwrap();
        for bad in [
            r#""hidden""#,
            r#"["hidden"]"#,
            r#"{"nas_password":"hidden"}"#,
            r#"{"nas_password":["hidden"]}"#,
            r#"{"nas_password":null}"#,
            r#"{"nas_password":{"set":null}}"#,
            r#"{"nas_password":{"set":["hidden"]}}"#,
            r#"{"nas_password":{"put":"hidden"}}"#,
            r#"{"nas_password":{"set":"hidden","hidden":1}}"#,
            r#"{"hidden":{"set":"hidden"}}"#,
            r#"{"channels":"hidden"}"#,
            r#"{"channels":null}"#,
            r#"{"channels":[{"set":"hidden"}]}"#,
            r#"{"channels":{"tg":"hidden"}}"#,
            r#"{"channels":{"tg":null}}"#,
            r#"{"channels":{"tg":{"set":["hidden"]}}}"#,
            r#"{"channels":{"tg":{"set":"hidden","hidden":1}}}"#,
            r#"{"channels":{"ok":"clear","tg":{"put":"hidden"}}}"#,
        ] {
            let frame = format!(
                r#"{{"id":1,"body":{{"op":"set_config_with_credentials","args":{{"config":{config},"credentials":{bad}}}}}}}"#
            );
            let e = serde_json::from_str::<ClientFrame>(&frame).expect_err(bad).to_string();
            assert!(!e.contains("hidden"), "{e}");
        }
        // Nested deeper than any request, or cut off: an error, no crash.
        for bad in ["[".repeat(100_000), format!("{}1{}", "[".repeat(500), "]".repeat(500))] {
            let args = format!(r#"{{"config":{config},"credentials":{{"nas_password":{bad}}}}}"#);
            let frame = format!(r#"{{"id":1,"body":{{"op":"set_config_with_credentials","args":{args}}}}}"#);
            assert!(serde_json::from_str::<ClientFrame>(&frame).is_err());
            let channels = format!(r#"{{"channels":{{"tg":{bad}}}}}"#);
            assert!(serde_json::from_str::<DeviceCredentials>(&channels).is_err());
        }
        // Named twice: the last one, as everywhere in JSON; never both.
        let twice = r#"{"nas_password":{"set":"a"},"nas_password":"clear"}"#;
        let twice: DeviceCredentials = serde_json::from_str(twice).unwrap();
        assert_eq!(twice.nas_password, SecretChange::Clear);
        // Left out altogether: not a request.
        let frame = format!(r#"{{"id":1,"body":{{"op":"set_config_with_credentials","args":{{"config":{config}}}}}}}"#);
        assert!(serde_json::from_str::<ClientFrame>(&frame).is_err());
        let frame = r#"{"id":1,"body":{"op":"set_config_with_credentials","args":{"credentials":{}}}}"#;
        assert!(serde_json::from_str::<ClientFrame>(frame).is_err());
    }

    fn snmp_passwords(args: &str) -> Result<SnmpPasswords, String> {
        let frame = format!(r#"{{"id":1,"body":{{"op":"set_snmp_passwords","args":{args}}}}}"#);
        let frame = serde_json::from_str::<ClientFrame>(&frame).map_err(|e| e.to_string())?;
        let Request::SetSnmpPasswords(p) = frame.body else {
            panic!("another request")
        };
        Ok(p)
    }

    /// What arrives is what was sent: also that a password is cleared, not kept.
    #[test]
    fn snmp_passwords_on_the_wire() {
        // A password is never taken for one of the other two.
        let words = ["authpass1", "clear", "keep", "null", "{\"clear\":true}", ""].map(set);
        let all = [&[SecretChange::Keep, SecretChange::Clear][..], &words].concat();
        for auth in &all {
            for privacy in &all {
                let sent = SnmpPasswords {
                    auth: auth.clone(),
                    privacy: privacy.clone(),
                };
                let body = Request::SetSnmpPasswords(sent.clone());
                assert!(body.requires_admin() && !body.grantable());
                let frame = serde_json::to_string(&ClientFrame { id: 1, body }).unwrap();
                let back: ClientFrame = serde_json::from_str(&frame).unwrap();
                assert!(
                    matches!(back.body, Request::SetSnmpPasswords(got) if got == sent),
                    "{frame}"
                );
            }
        }
    }

    /// Requests of the version before: a string sets, null or no field keeps. What it could
    /// say is still said the same way, so it understands us, too.
    #[test]
    fn snmp_passwords_of_the_former_version() {
        let (keep, pw) = (SecretChange::Keep, || set("authpass1"));
        for (args, auth, privacy) in [
            ("{}", keep.clone(), keep.clone()),
            (r#"{"auth":null,"privacy":null}"#, keep.clone(), keep.clone()),
            (r#"{"auth":"authpass1"}"#, pw(), keep.clone()),
            (r#"{"auth":null,"privacy":"authpass1"}"#, keep.clone(), pw()),
            (r#"{"auth":"clear","privacy":"keep"}"#, set("clear"), set("keep")),
        ] {
            assert_eq!(snmp_passwords(args), Ok(SnmpPasswords { auth, privacy }), "{args}");
        }
        let sent = |auth, privacy| serde_json::to_string(&SnmpPasswords { auth, privacy }).unwrap();
        assert_eq!(sent(pw(), keep.clone()), r#"{"auth":"authpass1","privacy":null}"#);
        assert_eq!(
            sent(keep, SecretChange::Clear),
            r#"{"auth":null,"privacy":{"clear":true}}"#
        );
    }

    /// Malformed ones are refused, and neither the error (which is logged) nor `Debug` has a
    /// value.
    #[test]
    fn malformed_snmp_passwords_are_refused_unquoted() {
        let shown = Request::SetSnmpPasswords(SnmpPasswords {
            auth: set("hidden-1"),
            privacy: set("hidden-2"),
        });
        let shown = format!("{shown:?} {shown:#?}");
        assert!(!shown.contains("hidden") && shown.contains("Set(…)"), "{shown}");

        for bad in [
            "null",
            r#""hidden""#,
            r#"["hidden","hidden"]"#,
            r#"{"auth":["hidden"]}"#,
            r#"{"auth":735}"#,
            r#"{"auth":true}"#,
            r#"{"auth":{}}"#,
            r#"{"auth":{"clear":false}}"#,
            r#"{"auth":{"clear":"hidden"}}"#,
            r#"{"auth":{"clear":true,"hidden":1}}"#,
            r#"{"auth":{"hidden":true}}"#,
            r#"{"auth":"authpass1","privacy":["hidden"]}"#,
            r#"{"auth":"authpass1","hidden":"hidden"}"#,
        ] {
            let e = snmp_passwords(bad).expect_err(bad);
            assert!(!e.contains("hidden") && !e.contains("735"), "{e}");
        }
        // Nested deeper than any request, or cut off: an error, no crash.
        for bad in ["[".repeat(100_000), format!("{}1{}", "[".repeat(500), "]".repeat(500))] {
            assert!(snmp_passwords(&format!(r#"{{"auth":{bad}}}"#)).is_err());
        }
        // Named twice: the last one, as everywhere in JSON.
        let twice = snmp_passwords(r#"{"auth":"authpass1","auth":{"clear":true}}"#).unwrap();
        assert_eq!(twice.auth, SecretChange::Clear);
        // Left out altogether: not a request.
        assert!(serde_json::from_str::<ClientFrame>(r#"{"id":1,"body":{"op":"set_snmp_passwords"}}"#).is_err());
    }

    #[test]
    fn credentials_are_checked() {
        let nas = |u: &str, p: &str| DeviceCredentials {
            nas_username: set(u),
            nas_password: set(p),
            ..Default::default()
        };
        let ups = |p: &str| DeviceCredentials {
            ups_password: set(p),
            ..Default::default()
        };
        assert_eq!(nas("  admin ", " p ").checked(), Ok(nas("admin", " p ")));
        let cleared = DeviceCredentials {
            nas_username: SecretChange::Clear,
            nas_password: SecretChange::Clear,
            ups_password: SecretChange::Keep,
            ..Default::default()
        };
        assert_eq!(nas(" ", "").checked(), Ok(cleared.clone()));
        assert_eq!(cleared.clone().checked(), Ok(cleared));
        let long = |n: usize| "é".repeat(n / 2);
        let max = DeviceCredentials::MAX_PASSWORD;
        assert!(ups(&long(max)).checked().is_ok() && nas("a", &long(max)).checked().is_ok());
        for bad in [
            ups(&long(max + 2)),
            nas("a", &long(max + 2)),
            nas(&long(66), "p"),
            ups("a\nSET x"),
            ups("a\0"),
            nas("a", "b\r"),
            nas("a\nb", "p"),
            ups("\u{85}"),
        ] {
            assert!(bad.clone().checked().is_err(), "{bad:?}");
        }
    }

    fn channels<const N: usize>(changes: [(&str, SecretChange); N]) -> DeviceCredentials {
        DeviceCredentials {
            channels: changes.map(|(id, c)| (id.to_string(), c)).into(),
            ..Default::default()
        }
    }

    /// The channels travel inside the credentials, where a service that does not know them
    /// refuses the request; without any, the request is the one it knows.
    #[test]
    fn channel_secrets_on_the_wire() {
        // A secret is never taken for one of the other two.
        let sent = channels([
            ("a", SecretChange::Keep),
            ("b", SecretChange::Clear),
            ("c", set("clear")),
            ("d", set("keep")),
            ("e", set("null")),
            ("f", set("{\"set\":\"x\"}")),
        ]);
        let j = serde_json::to_string(&sent).unwrap();
        assert_eq!(serde_json::from_str::<DeviceCredentials>(&j).unwrap(), sent, "{j}");
        let one = serde_json::to_value(channels([("tg", set("1:abc"))])).unwrap();
        assert_eq!(one["channels"], serde_json::json!({"tg": {"set": "1:abc"}}));
        assert_eq!(
            serde_json::to_string(&DeviceCredentials::default()).unwrap(),
            r#"{"nas_username":"keep","nas_password":"keep","ups_password":"keep"}"#
        );
        // Named twice: the last one, as everywhere in JSON.
        let twice = r#"{"channels":{"tg":{"set":"a"},"tg":"clear"}}"#;
        let twice: DeviceCredentials = serde_json::from_str(twice).unwrap();
        assert_eq!(twice, channels([("tg", SecretChange::Clear)]));
    }

    #[test]
    fn channel_secrets_are_checked() {
        let max = DeviceCredentials::MAX_CHANNEL_SECRET;
        let id = "a-0".repeat(10);
        let fine = channels([
            (&id, set(&"x".repeat(max))),
            ("b", SecretChange::Clear),
            ("c", SecretChange::Keep),
        ]);
        assert_eq!(fine.clone().checked(), Ok(fine));
        assert_eq!(
            channels([("a", set(""))]).checked(),
            Ok(channels([("a", SecretChange::Clear)]))
        );
        let long_id = "a".repeat(33);
        for id in ["", "A", "a b", "a.b", "a_b", "../a", "é", "a\n", long_id.as_str()] {
            for change in [set("secret-1"), SecretChange::Clear, SecretChange::Keep] {
                let e = channels([("ok", SecretChange::Clear), (id, change)]).checked();
                assert_eq!(e, Err("forwarding: bad channel id"), "{id:?}");
            }
        }
        let long = "x".repeat(max + 1);
        for bad in [long.as_str(), "secret-1\r\n", "secret-1\0", "secret-1\u{85}"] {
            let e = channels([("ok", set("fine")), ("tg", set(bad))]).checked().unwrap_err();
            assert!(!e.contains("secret-1") && e.starts_with("forwarding: "), "{e}");
        }
    }

    /// Resets that change when the PC shuts down or reopen a replay window need an
    /// administrator.
    #[test]
    fn resets_need_an_administrator() {
        assert!(Request::ResetUpsCalibration.requires_admin());
        assert!(Request::ResetSnmpState.requires_admin());
        assert!(!Request::SnmpStatus.requires_admin());
    }

    /// The buttons of the countdown work for the user at the PC without UAC, and they are not
    /// among the rate-limited requests to other machines.
    #[test]
    fn the_countdown_buttons_need_no_administrator() {
        for r in [Request::CancelShutdown, Request::ShutdownNow] {
            assert!(!r.requires_admin() && !r.grantable(), "{r:?}");
            assert!(r.outbound_kind().is_none() && !r.targets_this_pc(), "{r:?}");
        }
        let j = serde_json::to_string(&Request::ShutdownNow).unwrap();
        assert_eq!(j, r#"{"op":"shutdown_now"}"#);
        assert!(matches!(serde_json::from_str(&j).unwrap(), Request::ShutdownNow));
    }
    use nlm_core::forward::{Channel, ChannelKind};

    fn draft(kind: ChannelKind) -> Request {
        Request::TestChannelDraft {
            channel: Channel {
                id: "t".into(),
                name: "t".into(),
                enabled: true,
                kind,
            },
            secret: None,
        }
    }

    /// The tests a non-administrator may start make the SYSTEM service connect somewhere;
    /// they must not reach services on the PC itself (SSRF to loopback).
    #[test]
    fn outbound_requests_to_this_pc_are_recognised() {
        let nas = |url: &str| Request::NasTest {
            url: url.into(),
            username: Some("u".into()),
            password: Some("p".into()),
            verify_tls: false,
        };
        let ups = |host: &str| Request::UpsTest {
            host: host.into(),
            port: 3493,
            ups: "ups".into(),
            username: String::new(),
            password: Some("p".into()),
        };
        for local in [
            nas("http://127.0.0.1:8080/"),
            nas("https://LOCALHOST/"),
            nas("http://[::1]:5000"),
            nas("http://0.0.0.0"),
            ups("127.0.0.2"),
            ups("localhost"),
            Request::UpsScan("127.0.0".into()),
            // Short and numeric forms the Windows resolver turns into 127.0.0.1.
            ups("127.1"),
            ups("2130706433"),
            ups("0x7f000001"),
            ups("127.000.000.001"),
            nas("http://0177.0.0.1/"),
            Request::UpsScan("127.00.0".into()),
            nas("http://[::ffff:127.0.0.1]/"),
            // IPv6 as the connection takes it: in brackets, with a scope, IPv4-mapped.
            ups("::1"),
            ups("[::1]"),
            ups(" [::1] "),
            ups("[::1%1]"),
            ups("::1%1"),
            ups("[::1%25eth0]"),
            ups("[0:0:0:0:0:0:0:1]"),
            ups("[::]"),
            ups("[::%1]"),
            ups("::ffff:127.0.0.1"),
            ups("[::ffff:127.0.0.1]"),
            ups("[::ffff:7f00:1]"),
            ups("[::ffff:0.0.0.0]"),
            nas("http://[::1%251]:8080/"),
            // Names Windows itself takes for this PC.
            ups("loopback"),
            ups("LOOPBACK."),
            nas("http://loopback:8080/"),
            nas("http://Loopback.:8080/"),
            ups("localhost.localdomain"),
            ups("x.LocalHost."),
            draft(ChannelKind::Email {
                host: "loopback".into(),
                port: 25,
                security: Default::default(),
                username: String::new(),
                from: "a@b.c".into(),
                to: vec!["a@b.c".into()],
                verify_tls: true,
            }),
            draft(ChannelKind::Ntfy {
                server: "http://[::1%1]:2586".into(),
                topic: "t".into(),
            }),
            draft(ChannelKind::Email {
                host: "[::1]".into(),
                port: 25,
                security: Default::default(),
                username: String::new(),
                from: "a@b.c".into(),
                to: vec!["a@b.c".into()],
                verify_tls: true,
            }),
            draft(ChannelKind::Webhook {
                url: "http://127.0.0.1:9000/x".into(),
            }),
            draft(ChannelKind::Ntfy {
                server: "http://localhost:2586".into(),
                topic: "t".into(),
            }),
            draft(ChannelKind::Email {
                host: "127.0.0.1".into(),
                port: 25,
                security: Default::default(),
                username: String::new(),
                from: "a@b.c".into(),
                to: vec!["a@b.c".into()],
                verify_tls: true,
            }),
        ] {
            assert!(local.targets_this_pc(), "{local:?}");
        }
        for remote in [
            nas("http://192.168.137.92:8080/"),
            ups("192.168.137.92"),
            ups("nas.local"),
            ups("1e100.net"),
            ups("loopback.example.com"),
            ups("notlocalhost"),
            ups("[fe80::1%5]"),
            ups("fe80::1%5"),
            ups("[::ffff:192.168.137.92]"),
            nas("http://[fd00::1]:8080/"),
            Request::UpsScan("192.168.137".into()),
            draft(ChannelKind::Webhook {
                url: "https://example.com/hook".into(),
            }),
            Request::NasStatus,
        ] {
            assert!(!remote.targets_this_pc(), "{remote:?}");
        }
        // The PC's own name (Windows always sets it).
        if let Ok(name) = std::env::var("COMPUTERNAME") {
            for host in [
                name.clone(),
                name.to_ascii_lowercase(),
                format!("{name}."),
                format!("{name}.local"),
            ] {
                assert!(ups(&host).targets_this_pc() && nas(&format!("http://{host}:8080/")).targets_this_pc());
            }
            assert!(!ups(&format!("{name}x")).targets_this_pc());
        }
        // COMPUTERNAME holds at most 15 characters of it.
        #[cfg(windows)]
        {
            let name = super::dns_host_name().expect("Windows has a host name");
            assert!(ups(&name).targets_this_pc() && ups(&format!("{name}.local")).targets_this_pc());
        }
        let own = ["A-LONG-NAME-OF-", "a-long-name-of-a-pc"].map(String::from);
        for host in ["a-long-name-of-", "a-long-name-of-a-pc", "a-long-name-of-a-pc.local"] {
            assert!(super::is_own_name(host, &own), "{host}");
        }
        for host in ["a-long-name-of-a", "a-long-name-of-a-pc.example.com", "", ".local"] {
            assert!(
                !super::is_own_name(host, &own) && !super::is_own_name(host, &[String::new()]),
                "{host}"
            );
        }
    }
}
