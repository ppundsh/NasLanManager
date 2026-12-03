use nlm_core::config::AppConfig;
use nlm_core::config::RetentionPolicy;
use nlm_core::net::{DhcpStatus, NetworkReport};
use nlm_core::netplan::Journal;
use nlm_core::notification::{Counts, Notification, Query, RetentionReport, Severity};
use nlm_core::smtp::{CertInfo, SmtpStatus, SyslogStatus};
use serde::{Deserialize, Serialize};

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
    /// Store (Some(Some)), clear (Some(None)) or keep (None) the SNMPv3 user's passwords
    /// (encrypted store; at least 8 characters).
    SetSnmpPasswords {
        auth: Option<Option<String>>,
        privacy: Option<Option<String>>,
    },
    /// State of the syslog receiver.
    SyslogStatus,
    /// State of the SNMP trap receiver.
    SnmpStatus,
    /// State of the webhook receiver.
    WebhookStatus,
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

impl Request {
    /// Admin requests that a process granted with [`Request::GrantUpsCommands`] may send.
    pub fn grantable(&self) -> bool {
        // Commands that can cut the PC's power always need an elevated caller: a process
        // that got into the control center during a grant must not switch the UPS off
        // (docs/security-review.zh-TW.md F9).
        matches!(self, Request::UpsRun(c) if !nlm_core::ups::affects_output(c))
    }

    /// Requests that change service configuration or create data need an elevated
    /// (administrator) client; everything about reading and managing notifications does not.
    /// Requests that make the service contact another machine, which any local user may ask
    /// for: rate-limited for non-administrators (docs/security-review.zh-TW.md L2).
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
                | Request::Inject(_)
                | Request::ApplyNetwork
                | Request::RevertNetwork
                | Request::SetSmtpPassword(_)
                | Request::SetSnmpPasswords { .. }
                | Request::SetWebhookToken(_)
                | Request::SetChannelSecret { .. }
                | Request::UpsRun(_)
                | Request::GrantUpsCommands { .. }
                | Request::SetUpsPassword(_)
                | Request::SetNasPassword(_)
                | Request::SetNasUsername(_)
                | Request::NasProbe
                | Request::RenewCertificate
        )
    }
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
    /// Delivery counts changed.
    Forward(nlm_core::forward::ForwardStatus),
    /// UPS values, link or countdown changed.
    Ups(Box<nlm_core::ups::UpsStatus>),
    /// NAS status read.
    Nas(Box<nlm_core::nas::NasStatus>),
}
