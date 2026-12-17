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
            if h == "localhost" || h.ends_with(".localhost") {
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
                | Request::ResetUpsCalibration
                | Request::ResetSnmpState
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
    use super::Request;

    /// Resets that change when the PC shuts down or reopen a replay window need an
    /// administrator.
    #[test]
    fn resets_need_an_administrator() {
        assert!(Request::ResetUpsCalibration.requires_admin());
        assert!(Request::ResetSnmpState.requires_admin());
        assert!(!Request::SnmpStatus.requires_admin());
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
            Request::UpsScan("192.168.137".into()),
            draft(ChannelKind::Webhook {
                url: "https://example.com/hook".into(),
            }),
            Request::NasStatus,
        ] {
            assert!(!remote.targets_this_pc(), "{remote:?}");
        }
    }
}
