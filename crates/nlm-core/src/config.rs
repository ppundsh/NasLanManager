//! Service configuration (stored as TOML/JSON in %ProgramData%\NasLanManager).
//! Secrets (passwords, tokens) are NOT part of this file; they live in the encrypted store.

use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub network: NetworkConfig,
    pub retention: RetentionPolicy,
    pub smtp: SmtpConfig,
    pub syslog: SyslogConfig,
    pub snmp: SnmpConfig,
    pub webhook: WebhookConfig,
    /// Time server for the NAS (NTP).
    pub ntp: NtpConfig,
    /// Rules and channels for forwarding (M5).
    pub forward: crate::forward::ForwardConfig,
    /// UPS monitoring through NUT (M6).
    pub ups: crate::ups::UpsConfig,
    /// NAS status (M6).
    pub nas: crate::nas::NasConfig,
    pub updates: crate::update::UpdateConfig,
    /// Who may send to the receivers (SMTP, syslog, SNMP, webhook).
    pub senders: SenderAccess,
    pub tls: TlsSettings,
    /// Network protection on the direct link (rate limits, ARP watch, pinning…).
    pub guard: crate::guard::GuardConfig,
}

/// TLS of the receivers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TlsSettings {
    /// Accept clients that offer only old key exchanges (DHE_RSA / RSA with CBC-SHA, no
    /// ECDHE), as QTS 4.3 does; served by the Windows TLS stack (SChannel), TLS 1.2 minimum.
    /// No forward secrecy with RSA key exchange.
    pub allow_legacy: bool,
}

impl Default for TlsSettings {
    fn default() -> Self {
        Self { allow_legacy: true }
    }
}

/// The receivers accept only these senders. By default: the devices with a fixed address in
/// the DHCP settings (the NAS), checked against their MAC address.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SenderAccess {
    /// The fixed addresses of `network.dhcp.reservations` (with their MAC addresses).
    pub fixed_devices: bool,
    /// More addresses (no MAC check).
    pub extra: Vec<Ipv4Addr>,
    /// This PC itself (tests); off by default.
    pub allow_local: bool,
    /// Refuse a fixed device whose IP currently answers with another MAC address (another
    /// device using the NAS's address).
    pub verify_mac: bool,
}

impl Default for SenderAccess {
    fn default() -> Self {
        Self {
            fixed_devices: true,
            extra: Vec::new(),
            allow_local: false,
            verify_mac: true,
        }
    }
}

/// The e-mail receiver (M3). It listens only on the direct link's host address, and only
/// while this software manages the link (managed / managed + internet modes). The password
/// is not part of this file: it lives in the encrypted store (secret `smtp.password`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SmtpConfig {
    pub enabled: bool,
    pub port: u16,
    pub security: SmtpSecurity,
    /// Only senders that log in with `username` and the stored password are accepted.
    pub require_auth: bool,
    pub username: String,
}

/// How the connection is protected (a self-signed certificate is generated for TLS).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    /// Plain SMTP.
    #[default]
    None,
    /// Plain first, then STARTTLS (required before logging in or sending).
    StartTls,
    /// TLS from the first byte ("SSL/TLS", usually port 465).
    Tls,
}

impl SmtpSecurity {
    pub const ALL: [SmtpSecurity; 3] = [SmtpSecurity::None, SmtpSecurity::StartTls, SmtpSecurity::Tls];

    /// The port usually paired with it.
    pub fn usual_port(self) -> u16 {
        match self {
            SmtpSecurity::None => 25,
            SmtpSecurity::StartTls => 587,
            SmtpSecurity::Tls => 465,
        }
    }
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 25,
            security: SmtpSecurity::None,
            require_auth: false,
            username: String::new(),
        }
    }
}

/// The HTTP receiver (M4): a generic JSON webhook plus ntfy- and Gotify-compatible publish
/// endpoints on TCP `port`, optionally over TLS (HTTPS). The token is not part of this file:
/// it lives in the encrypted store (secret `webhook.token`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WebhookConfig {
    pub enabled: bool,
    pub port: u16,
    pub tls: bool,
    /// Requests must carry the token (Bearer, Basic password, X-Gotify-Key or ?token=).
    pub require_token: bool,
    pub min_severity: crate::notification::Severity,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 8088,
            tls: false,
            require_token: true,
            min_severity: crate::notification::Severity::Info,
        }
    }
}

/// The time server (NTP, UDP `port`) the NAS can set its clock from: answers with this PC's
/// clock (Windows keeps it right). Off by default.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NtpConfig {
    pub enabled: bool,
    pub port: u16,
}

impl Default for NtpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 123,
        }
    }
}

/// The SNMP trap receiver (M4): SNMPv1 / v2c traps and informs, and SNMPv3 traps, on UDP
/// `port`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SnmpConfig {
    pub enabled: bool,
    pub port: u16,
    /// Accept SNMPv1 / v2c (community) messages.
    pub accept_community: bool,
    /// Traps with another community are refused.
    pub community: String,
    pub v3: SnmpV3Config,
    pub min_severity: crate::notification::Severity,
}

/// The SNMPv3 user. Its passwords are not part of this file: they live in the encrypted
/// store (secrets `snmp.v3.auth` / `snmp.v3.priv`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SnmpV3Config {
    /// Empty: SNMPv3 messages are refused.
    pub user: String,
    /// Messages must be at least this strongly protected.
    pub auth: crate::usm::AuthProtocol,
    /// Needs `auth`.
    pub privacy: crate::usm::PrivProtocol,
    /// Leave engine-discovery probes unanswered (they never raise a warning either way).
    /// Answered by default: a sender that probes first (Informs, some Traps) then sends.
    pub ignore_discovery: bool,
}

impl SnmpV3Config {
    pub fn enabled(&self) -> bool {
        !self.user.is_empty()
    }

    /// Why this cannot be used (English, for errors).
    pub fn issue(&self) -> Option<&'static str> {
        if self.user.len() > 32 {
            Some("SNMPv3 user name: at most 32 bytes")
        } else if self.user.chars().any(char::is_control) {
            Some("SNMPv3 user name: no control characters")
        } else if self.privacy != crate::usm::PrivProtocol::None && self.auth == crate::usm::AuthProtocol::None {
            Some("SNMPv3 privacy needs authentication")
        } else {
            None
        }
    }
}

impl Default for SnmpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 162,
            accept_community: true,
            community: "public".into(),
            v3: SnmpV3Config::default(),
            min_severity: crate::notification::Severity::Warning,
        }
    }
}

/// The syslog receiver (M4): UDP and TCP on `port` of the direct link's host address.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SyslogConfig {
    pub enabled: bool,
    pub port: u16,
    /// Messages below this severity are dropped (a NAS logs a lot of routine lines).
    pub min_severity: crate::notification::Severity,
    /// TLS over TCP only (RFC 5425, usually port 6514); no plain UDP / TCP then.
    pub tls: bool,
}

impl Default for SyslogConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 514,
            min_severity: crate::notification::Severity::Warning,
            tls: false,
        }
    }
}

impl AppConfig {
    /// The TCP port the e-mail receiver needs open, when it runs at all.
    pub fn smtp_port(&self) -> Option<u16> {
        let managed = matches!(
            self.network.mode,
            NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat
        );
        (self.smtp.enabled && managed && self.smtp.port != 0).then_some(self.smtp.port)
    }

    /// The port (UDP and TCP) the syslog receiver needs open, when it runs at all.
    pub fn syslog_port(&self) -> Option<u16> {
        (self.syslog.enabled && self.managed() && self.syslog.port != 0).then_some(self.syslog.port)
    }

    /// The UDP port the trap receiver needs open, when it runs at all.
    pub fn snmp_port(&self) -> Option<u16> {
        (self.snmp.enabled && self.managed() && self.snmp.port != 0).then_some(self.snmp.port)
    }

    /// The UDP port the time server needs open, when it runs at all.
    pub fn ntp_port(&self) -> Option<u16> {
        (self.ntp.enabled && self.managed() && self.ntp.port != 0).then_some(self.ntp.port)
    }

    /// Two running receivers (or a receiver and DHCP) on the same UDP or TCP port: one of
    /// them could not bind.
    pub fn port_conflict(&self) -> Option<&'static str> {
        let plain_syslog = self.syslog_port().filter(|_| !self.syslog.tls);
        let udp = [
            ("DHCP", self.managed().then_some(67)),
            ("Syslog", plain_syslog),
            ("SNMP", self.snmp_port()),
            ("NTP", self.ntp_port()),
        ];
        let tcp = [
            ("SMTP", self.smtp_port()),
            ("Syslog", self.syslog_port()),
            ("Webhook", self.webhook_port()),
        ];
        let clash = |list: &[(&str, Option<u16>)]| {
            let ports: Vec<u16> = list.iter().filter_map(|(_, p)| *p).collect();
            (1..ports.len()).any(|i| ports[..i].contains(&ports[i]))
        };
        if clash(&udp) {
            Some("two receivers (or a receiver and DHCP, UDP 67) use the same UDP port")
        } else if clash(&tcp) {
            Some("two receivers use the same TCP port")
        } else {
            None
        }
    }

    /// The TCP port the webhook receiver needs open, when it runs at all.
    pub fn webhook_port(&self) -> Option<u16> {
        (self.webhook.enabled && self.managed() && self.webhook.port != 0).then_some(self.webhook.port)
    }

    pub fn managed(&self) -> bool {
        matches!(
            self.network.mode,
            NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat
        )
    }
}

/// How the direct link to the NAS is managed. See CLAUDE.md §5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    /// Nothing is managed.
    #[default]
    Off,
    /// Our DHCP server only; no router / DNS options, the NAS has no internet via this PC.
    ManagedOnly,
    /// Our DHCP server plus a WinNAT `NetNat`; router / DNS options are handed out.
    ManagedWithNat,
    /// Windows ICS does NAT + DHCP; we only toggle it and show its state.
    Ics,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NetworkConfig {
    pub mode: NetworkMode,
    /// Stable identifier of the selected adapter (interface GUID / LUID as string).
    pub interface_id: Option<String>,
    /// Static address given to the PC's adapter, e.g. 10.77.0.1/24.
    pub host_address: Ipv4Addr,
    pub prefix_len: u8,
    pub dhcp: DhcpConfig,
    /// DNS servers handed out in the WinNAT mode; empty = those of the uplink adapters.
    pub nat_dns: Vec<Ipv4Addr>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            mode: NetworkMode::Off,
            interface_id: None,
            host_address: Ipv4Addr::new(10, 77, 0, 1),
            prefix_len: 24,
            dhcp: DhcpConfig::default(),
            nat_dns: Vec::new(),
        }
    }
}

/// A problem with the direct-link settings (checked by the GUI while editing and by the
/// service before it saves them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetIssue {
    BadPrefix(u8),
    /// The host address is the network or broadcast address of its subnet.
    HostNotUsable,
    RangeOutside(Ipv4Addr),
    RangeInverted,
    HostInRange,
    ReservationOutside(Ipv4Addr),
    ReservationIsHost(Ipv4Addr),
    DuplicateIp(Ipv4Addr),
    DuplicateMac(String),
    BadMac(String),
    LeaseOutOfRange,
}

impl NetIssue {
    pub fn describe(&self, zh: bool) -> String {
        let (min, max) = NetworkConfig::LEASE_SECS;
        match (self, zh) {
            (NetIssue::BadPrefix(p), true) => format!("前綴 /{p} 不可用（需 /8–/30）"),
            (NetIssue::BadPrefix(p), false) => format!("prefix /{p} is not usable (/8–/30)"),
            (NetIssue::HostNotUsable, true) => "本機 IP 不能是網段位址或廣播位址".into(),
            (NetIssue::HostNotUsable, false) => "the host IP is the network or broadcast address".into(),
            (NetIssue::RangeOutside(ip), true) => format!("派發範圍的 {ip} 不在本機 IP 的網段內"),
            (NetIssue::RangeOutside(ip), false) => format!("range address {ip} is outside the host's subnet"),
            (NetIssue::RangeInverted, true) => "派發範圍的起點在終點之後".into(),
            (NetIssue::RangeInverted, false) => "the range starts after it ends".into(),
            (NetIssue::HostInRange, true) => "本機 IP 落在派發範圍內".into(),
            (NetIssue::HostInRange, false) => "the host IP lies inside the range".into(),
            (NetIssue::ReservationOutside(ip), true) => format!("固定 IP {ip} 不在本機 IP 的網段內"),
            (NetIssue::ReservationOutside(ip), false) => format!("fixed address {ip} is outside the host's subnet"),
            (NetIssue::ReservationIsHost(ip), true) => format!("固定 IP {ip} 與本機 IP 相同"),
            (NetIssue::ReservationIsHost(ip), false) => format!("fixed address {ip} is the host IP"),
            (NetIssue::DuplicateIp(ip), true) => format!("固定 IP {ip} 重複"),
            (NetIssue::DuplicateIp(ip), false) => format!("fixed address {ip} is used twice"),
            (NetIssue::DuplicateMac(m), true) => format!("MAC {m} 重複"),
            (NetIssue::DuplicateMac(m), false) => format!("MAC {m} is listed twice"),
            (NetIssue::BadMac(m), true) => format!("MAC「{m}」格式不正確"),
            (NetIssue::BadMac(m), false) => format!("invalid MAC '{m}'"),
            (NetIssue::LeaseOutOfRange, true) => {
                format!("租約需在 {} 分鐘到 {} 天之間", min / 60, max / 86_400)
            }
            (NetIssue::LeaseOutOfRange, false) => {
                format!("the lease must be {} minutes to {} days", min / 60, max / 86_400)
            }
        }
    }
}

impl NetworkConfig {
    /// Lease time limits, seconds.
    pub const LEASE_SECS: (u32, u32) = (120, 30 * 86_400);

    /// Problems that make the DHCP settings unusable (empty = fine). Only meaningful for the
    /// managed modes; ICS and off ignore these settings.
    pub fn issues(&self) -> Vec<NetIssue> {
        let mut out = Vec::new();
        let p = self.prefix_len;
        if !(8..=30).contains(&p) {
            out.push(NetIssue::BadPrefix(p));
            return out;
        }
        let m = u32::MAX << (32 - p as u32);
        let host = u32::from(self.host_address);
        let net = host & m;
        let usable = |ip: Ipv4Addr| {
            let v = u32::from(ip);
            v & m == net && v != net && v != net | !m
        };
        if !usable(self.host_address) {
            out.push(NetIssue::HostNotUsable);
        }
        let d = &self.dhcp;
        for ip in [d.range_start, d.range_end] {
            if !usable(ip) && !out.contains(&NetIssue::RangeOutside(ip)) {
                out.push(NetIssue::RangeOutside(ip));
            }
        }
        let (a, b) = (u32::from(d.range_start), u32::from(d.range_end));
        if a > b {
            out.push(NetIssue::RangeInverted);
        } else if (a..=b).contains(&host) {
            out.push(NetIssue::HostInRange);
        }
        let mut ips = Vec::new();
        let mut macs = Vec::new();
        for r in &d.reservations {
            match normalize_mac(&r.mac) {
                None => out.push(NetIssue::BadMac(r.mac.clone())),
                Some(mac) if macs.contains(&mac) => out.push(NetIssue::DuplicateMac(mac)),
                Some(mac) => macs.push(mac),
            }
            if r.ip == self.host_address {
                out.push(NetIssue::ReservationIsHost(r.ip));
            } else if !usable(r.ip) {
                out.push(NetIssue::ReservationOutside(r.ip));
            } else if ips.contains(&r.ip) {
                out.push(NetIssue::DuplicateIp(r.ip));
            }
            ips.push(r.ip);
        }
        for m in &d.allowed_macs {
            if normalize_mac(m).is_none() {
                out.push(NetIssue::BadMac(m.clone()));
            }
        }
        let (lo, hi) = Self::LEASE_SECS;
        if !(lo..=hi).contains(&d.lease_secs) {
            out.push(NetIssue::LeaseOutOfRange);
        }
        out
    }

    /// Moves the range and the fixed addresses into the subnet of a new host address, keeping
    /// their position inside the subnet (192.168.137.92 → 10.77.0.92). Addresses that would
    /// collide with the host or fall outside are left for [`Self::issues`] to report.
    pub fn move_subnet(&mut self, new_host: Ipv4Addr, new_prefix: u8) {
        let old_m = if (1..=32).contains(&self.prefix_len) {
            u32::MAX << (32 - self.prefix_len as u32)
        } else {
            0
        };
        let old_net = u32::from(self.host_address) & old_m;
        let in_old = |ip: Ipv4Addr| u32::from(ip) & old_m == old_net;
        let new_m = if (1..=32).contains(&new_prefix) {
            u32::MAX << (32 - new_prefix as u32)
        } else {
            0
        };
        let new_net = u32::from(new_host) & new_m;
        let map = |ip: Ipv4Addr| -> Ipv4Addr {
            if in_old(ip) && old_net != new_net {
                Ipv4Addr::from(new_net | (u32::from(ip) & !old_m & !new_m))
            } else {
                ip
            }
        };
        let d = &mut self.dhcp;
        d.range_start = map(d.range_start);
        d.range_end = map(d.range_end);
        for r in &mut d.reservations {
            r.ip = map(r.ip);
        }
        self.host_address = new_host;
        self.prefix_len = new_prefix;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DhcpConfig {
    pub range_start: Ipv4Addr,
    pub range_end: Ipv4Addr,
    pub lease_secs: u32,
    /// When true (the default) only MACs listed in `reservations` or `allowed_macs` get an address.
    pub whitelist_only: bool,
    pub allowed_macs: Vec<String>,
    pub reservations: Vec<Reservation>,
}

impl Default for DhcpConfig {
    fn default() -> Self {
        Self {
            range_start: Ipv4Addr::new(10, 77, 0, 100),
            range_end: Ipv4Addr::new(10, 77, 0, 199),
            lease_secs: 86_400,
            whitelist_only: true,
            allowed_macs: Vec::new(),
            reservations: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Reservation {
    /// "aa:bb:cc:dd:ee:ff"
    pub mac: String,
    pub ip: Ipv4Addr,
    pub label: String,
}

/// Notification retention (CLAUDE.md §6). `None` disables a step.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RetentionPolicy {
    /// Archive read, unpinned notifications this many days after they were read.
    pub archive_read_after_days: Option<u32>,
    /// Delete archived, unpinned notifications this many days after archiving.
    pub delete_archived_after_days: Option<u32>,
    /// Hard cap on stored notifications; the oldest archived (then oldest read) go first.
    pub max_notifications: Option<u32>,
}

impl RetentionPolicy {
    pub const DAYS_RANGE: (u32, u32) = (1, 3650);
    pub const MAX_RANGE: (u32, u32) = (100, 10_000_000);

    /// Values clamped to the supported ranges (applied to anything a client sends).
    pub fn sanitized(self) -> Self {
        let days = |v: Option<u32>| v.map(|d| d.clamp(Self::DAYS_RANGE.0, Self::DAYS_RANGE.1));
        Self {
            archive_read_after_days: days(self.archive_read_after_days),
            delete_archived_after_days: days(self.delete_archived_after_days),
            max_notifications: self
                .max_notifications
                .map(|m| m.clamp(Self::MAX_RANGE.0, Self::MAX_RANGE.1)),
        }
    }
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            archive_read_after_days: Some(7),
            delete_archived_after_days: Some(90),
            max_notifications: Some(50_000),
        }
    }
}

/// Normalizes a MAC address to lowercase colon form; None if malformed.
pub fn normalize_mac(s: &str) -> Option<String> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let seps = s
        .chars()
        .filter(|c| !c.is_ascii_hexdigit())
        .all(|c| matches!(c, ':' | '-' | '.'));
    if hex.len() != 12 || !seps {
        return None;
    }
    let lower = hex.to_ascii_lowercase();
    Some(
        lower
            .as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(":"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two receivers on one port: one of them (or DHCP) cannot bind. Refused when saving.
    #[test]
    fn receivers_need_distinct_ports() {
        let mut c = AppConfig::default();
        c.network.mode = NetworkMode::ManagedOnly;
        c.ntp.enabled = true;
        c.snmp.enabled = true;
        c.syslog.enabled = true;
        assert_eq!(c.port_conflict(), None);
        c.ntp.port = 67;
        assert!(c.port_conflict().is_some(), "UDP 67 is DHCP's");
        c.ntp.port = 162;
        assert!(c.port_conflict().is_some(), "NTP and SNMP");
        c.ntp.port = 123;
        c.syslog.port = 162;
        assert!(c.port_conflict().is_some(), "syslog UDP and SNMP");
        c.syslog.tls = true;
        assert_eq!(c.port_conflict(), None, "TLS syslog has no UDP");
        c.smtp.enabled = true;
        c.smtp.port = 162;
        assert!(c.port_conflict().is_some(), "TCP: syslog TLS and SMTP");
        c.smtp.port = 25;
        c.webhook.enabled = true;
        c.webhook.port = 25;
        assert!(c.port_conflict().is_some(), "TCP: SMTP and webhook");
        // Not running (not managed): nothing binds.
        c.network.mode = NetworkMode::default();
        if !c.managed() {
            assert_eq!(c.port_conflict(), None);
        }
    }

    #[test]
    fn mac_normalization() {
        assert_eq!(normalize_mac("AA-BB-CC-DD-EE-0F").as_deref(), Some("aa:bb:cc:dd:ee:0f"));
        assert_eq!(normalize_mac("aabb.ccdd.ee0f").as_deref(), Some("aa:bb:cc:dd:ee:0f"));
        assert_eq!(normalize_mac("aa:bb:cc"), None);
        assert_eq!(normalize_mac("aa:bb:cc:dd:ee:zz"), None);
    }

    #[test]
    fn config_defaults_roundtrip() {
        let c = AppConfig::default();
        let s = serde_json::to_string(&c).unwrap();
        let back: AppConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(back.network.dhcp.lease_secs, 86_400);
        assert!(back.network.dhcp.whitelist_only);
    }

    fn net() -> NetworkConfig {
        let mut n = NetworkConfig {
            host_address: Ipv4Addr::new(192, 168, 137, 1),
            ..Default::default()
        };
        n.dhcp.range_start = Ipv4Addr::new(192, 168, 137, 100);
        n.dhcp.range_end = Ipv4Addr::new(192, 168, 137, 199);
        n.dhcp.reservations.push(Reservation {
            mac: "00:08:9b:12:34:56".into(),
            ip: Ipv4Addr::new(192, 168, 137, 92),
            label: "NAS".into(),
        });
        n
    }

    #[test]
    fn network_issues() {
        assert_eq!(net().issues(), vec![]);
        assert_eq!(NetworkConfig::default().issues(), vec![], "defaults are valid");
        let mut n = net();
        n.dhcp.range_start = Ipv4Addr::new(192, 168, 137, 0);
        n.dhcp.range_end = Ipv4Addr::new(10, 0, 0, 5);
        n.dhcp.lease_secs = 30;
        n.dhcp.reservations.push(Reservation {
            mac: "00-08-9B-12-34-56".into(),
            ip: Ipv4Addr::new(192, 168, 137, 1),
            label: String::new(),
        });
        let i = n.issues();
        assert!(i.contains(&NetIssue::RangeOutside(Ipv4Addr::new(192, 168, 137, 0))));
        assert!(i.contains(&NetIssue::RangeOutside(Ipv4Addr::new(10, 0, 0, 5))));
        assert!(i.contains(&NetIssue::DuplicateMac("00:08:9b:12:34:56".into())));
        assert!(i.contains(&NetIssue::ReservationIsHost(Ipv4Addr::new(192, 168, 137, 1))));
        assert!(i.contains(&NetIssue::LeaseOutOfRange));
        let mut n = net();
        n.host_address = Ipv4Addr::new(192, 168, 137, 150);
        assert_eq!(n.issues(), vec![NetIssue::HostInRange]);
        n.prefix_len = 31;
        assert_eq!(n.issues(), vec![NetIssue::BadPrefix(31)]);
        assert!(!NetIssue::LeaseOutOfRange.describe(true).is_empty());
    }

    #[test]
    fn subnet_move_keeps_positions() {
        let mut n = net();
        n.move_subnet(Ipv4Addr::new(10, 77, 0, 1), 24);
        assert_eq!(n.dhcp.range_start, Ipv4Addr::new(10, 77, 0, 100));
        assert_eq!(n.dhcp.range_end, Ipv4Addr::new(10, 77, 0, 199));
        assert_eq!(n.dhcp.reservations[0].ip, Ipv4Addr::new(10, 77, 0, 92));
        assert_eq!(n.issues(), vec![]);
        // Same subnet, other host: nothing else moves.
        n.move_subnet(Ipv4Addr::new(10, 77, 0, 2), 24);
        assert_eq!(n.dhcp.reservations[0].ip, Ipv4Addr::new(10, 77, 0, 92));
    }

    #[test]
    fn retention_is_clamped() {
        let p = RetentionPolicy {
            archive_read_after_days: Some(0),
            delete_archived_after_days: Some(99_999),
            max_notifications: Some(5),
        }
        .sanitized();
        assert_eq!(p.archive_read_after_days, Some(1));
        assert_eq!(p.delete_archived_after_days, Some(3650));
        assert_eq!(p.max_notifications, Some(100));
        let off = RetentionPolicy {
            archive_read_after_days: None,
            delete_archived_after_days: None,
            max_notifications: None,
        };
        assert_eq!(off.sanitized(), off);
    }
}
