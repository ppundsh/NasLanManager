//! Read-only view of the PC's network (filled in by `nlm-netcfg` on Windows) and the rules
//! that decide on which adapter the DHCP server may run.

use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    Ethernet,
    Wifi,
    Loopback,
    Tunnel,
    Other,
}

impl AdapterKind {
    /// IANA ifType → kind.
    pub fn from_if_type(t: u32) -> Self {
        match t {
            6 => Self::Ethernet,
            71 => Self::Wifi,
            24 => Self::Loopback,
            131 => Self::Tunnel,
            _ => Self::Other,
        }
    }
}

/// Role in Windows Internet Connection Sharing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IcsRole {
    /// The upstream connection that is shared.
    Public,
    /// The connection that receives the shared internet (ICS runs DHCP / NAT on it).
    Private,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ipv4Cidr {
    pub addr: Ipv4Addr,
    pub prefix: u8,
}

impl Ipv4Cidr {
    pub fn network(&self) -> Ipv4Addr {
        let mask = if self.prefix == 0 {
            0
        } else {
            u32::MAX << (32 - self.prefix.min(32))
        };
        Ipv4Addr::from(u32::from(self.addr) & mask)
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        Ipv4Cidr {
            addr: ip,
            prefix: self.prefix,
        }
        .network()
            == self.network()
    }

    /// Whether the two networks share any address.
    pub fn overlaps(&self, other: &Ipv4Cidr) -> bool {
        let p = self.prefix.min(other.prefix);
        Ipv4Cidr {
            addr: self.addr,
            prefix: p,
        }
        .network()
            == Ipv4Cidr {
                addr: other.addr,
                prefix: p,
            }
            .network()
    }
}

impl std::fmt::Display for Ipv4Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl std::str::FromStr for Ipv4Cidr {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (a, p) = s.split_once('/').ok_or_else(|| format!("not a CIDR: {s}"))?;
        let addr = a.trim().parse().map_err(|_| format!("bad address: {a}"))?;
        let prefix: u8 = p.trim().parse().map_err(|_| format!("bad prefix: {p}"))?;
        if prefix > 32 {
            return Err(format!("bad prefix: {p}"));
        }
        Ok(Self { addr, prefix })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    pub if_index: u32,
    /// `{GUID}` of the interface (matches the ICS connection GUID).
    pub guid: String,
    /// Name shown in Windows ("乙太網路 2").
    pub name: String,
    pub description: String,
    pub mac: Option<String>,
    pub kind: AdapterKind,
    pub up: bool,
    pub ipv4: Vec<Ipv4Cidr>,
    pub gateways: Vec<Ipv4Addr>,
    /// The adapter is set to obtain its address by DHCP.
    pub dhcp_enabled: bool,
    pub dns: Vec<Ipv4Addr>,
    /// IPv4 forwarding on this interface (ICS turns it on).
    pub forwarding: Option<bool>,
    pub ics: Option<IcsRole>,
    /// Hyper-V / WSL / VMware / VPN virtual adapter (by description).
    pub virtual_adapter: bool,
}

/// Why the DHCP server may not run on an adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ineligible {
    NotEthernet,
    Virtual,
    Down,
    NoIpv4,
    /// Has a default gateway: it is an uplink (e.g. the office network).
    HasGateway,
    /// Gets its own address from a DHCP server: someone else's network.
    DhcpClient,
    /// The connection ICS shares: an uplink.
    IcsPublic,
    /// ICS runs its own DHCP here; it has to be turned off first (mode switch).
    IcsPrivate,
    /// Another program listens on UDP 67 at this adapter's address (an independent check:
    /// it also catches ICS when its configuration cannot be read).
    OtherDhcpServer,
    /// The ICS configuration could not be read, so the adapter cannot be judged.
    IcsUnknown,
}

impl Ineligible {
    pub fn describe(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::NotEthernet, true) => "不是有線網卡",
            (Self::NotEthernet, false) => "not a wired adapter",
            (Self::Virtual, true) => "虛擬網卡（Hyper-V、WSL、VMware、VPN）",
            (Self::Virtual, false) => "virtual adapter (Hyper-V, WSL, VMware, VPN)",
            (Self::Down, true) => "未連線",
            (Self::Down, false) => "disconnected",
            (Self::NoIpv4, true) => "沒有 IPv4 位址",
            (Self::NoIpv4, false) => "no IPv4 address",
            (Self::HasGateway, true) => "有預設閘道（是對外網路）",
            (Self::HasGateway, false) => "has a default gateway (an uplink)",
            (Self::DhcpClient, true) => "位址由其他 DHCP 伺服器配發",
            (Self::DhcpClient, false) => "gets its address from another DHCP server",
            (Self::IcsPublic, true) => "ICS 分享出去的對外連線",
            (Self::IcsPublic, false) => "the connection shared by ICS",
            (Self::IcsPrivate, true) => "ICS 正在這張網卡配發位址，需先停用 ICS",
            (Self::IcsPrivate, false) => "ICS hands out addresses here; turn ICS off first",
            (Self::OtherDhcpServer, true) => "已有其他程式在這張網卡的 UDP 67 提供 DHCP",
            (Self::OtherDhcpServer, false) => "another program serves DHCP (UDP 67) on this adapter",
            (Self::IcsUnknown, true) => "讀不到 ICS 設定（請以系統管理員執行）",
            (Self::IcsUnknown, false) => "ICS settings unreadable (run as administrator)",
        }
    }

    /// Blocked only until the mode is switched (the adapter is otherwise suitable).
    pub fn is_transient(self) -> bool {
        matches!(self, Self::IcsPrivate | Self::OtherDhcpServer | Self::IcsUnknown)
    }
}

/// Every reason the DHCP server must not run on `a` (empty = allowed). CLAUDE.md: never on an
/// adapter with a default gateway or a DHCP-assigned address.
///
/// `ics_known`: whether the ICS roles could be read; `udp67`: who listens on UDP 67;
/// `own_pid`: our own process (its socket does not count).
pub fn dhcp_blockers(a: &Adapter, ics_known: bool, udp67: &[PortOwner], own_pid: u32) -> Vec<Ineligible> {
    let mut v = Vec::new();
    if a.kind != AdapterKind::Ethernet {
        v.push(Ineligible::NotEthernet);
    }
    if a.virtual_adapter {
        v.push(Ineligible::Virtual);
    }
    if !a.up {
        v.push(Ineligible::Down);
    }
    if a.ipv4.is_empty() {
        v.push(Ineligible::NoIpv4);
    }
    if a.gateways.iter().any(|g| !g.is_unspecified()) {
        v.push(Ineligible::HasGateway);
    }
    if a.dhcp_enabled {
        v.push(Ineligible::DhcpClient);
    }
    match a.ics {
        Some(IcsRole::Public) => v.push(Ineligible::IcsPublic),
        Some(IcsRole::Private) => v.push(Ineligible::IcsPrivate),
        None if !ics_known => v.push(Ineligible::IcsUnknown),
        None => {}
    }
    // A socket bound to one of this adapter's addresses (not the wildcard: GlassWire binds
    // 0.0.0.0:67 and coexists with per-address servers, see docs/research §10).
    if udp67
        .iter()
        .any(|p| p.pid != own_pid && a.ipv4.iter().any(|c| c.addr == p.addr))
    {
        v.push(Ineligible::OtherDhcpServer);
    }
    v
}

/// Words in adapter descriptions that mark virtual adapters.
const VIRTUAL_HINTS: [&str; 10] = [
    "hyper-v",
    "vethernet",
    "wsl",
    "vmware",
    "virtualbox",
    "tap-windows",
    "wireguard",
    "wintun",
    "openvpn",
    "loopback",
];

pub fn looks_virtual(name: &str, description: &str) -> bool {
    let s = format!("{name} {description}").to_lowercase();
    VIRTUAL_HINTS.iter().any(|h| s.contains(h))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortOwner {
    pub addr: Ipv4Addr,
    pub port: u16,
    pub pid: u32,
    /// Executable name, if it could be read.
    pub process: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetNat {
    pub name: String,
    pub internal_prefix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Neighbor {
    pub if_index: u32,
    pub ip: Ipv4Addr,
    pub mac: String,
}

/// One shared connection, as saved before ICS is turned off (to turn it back on).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IcsShare {
    pub guid: String,
    pub name: String,
    pub role: IcsRole,
}

/// Everything `nlm-cli net` shows. Each part may fail on its own (shown as an error line).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkReport {
    pub adapters: Result<Vec<Adapter>, String>,
    /// Why the ICS roles are unknown (None = read fine).
    pub ics_error: Option<String>,
    pub udp67: Result<Vec<PortOwner>, String>,
    pub netnat: Result<Vec<NetNat>, String>,
    pub neighbors: Result<Vec<Neighbor>, String>,
}

impl NetworkReport {
    pub fn blockers(&self, a: &Adapter) -> Vec<Ineligible> {
        let owners = self.udp67.as_deref().unwrap_or(&[]);
        dhcp_blockers(a, self.ics_error.is_none(), owners, std::process::id())
    }

    /// Plain-text report for the terminal.
    pub fn render(&self, zh: bool) -> String {
        use std::fmt::Write;
        let t = |a: &'static str, b: &'static str| if zh { a } else { b };
        let mut o = String::new();
        let _ = writeln!(o, "== {}", t("網卡", "Adapters"));
        if let Some(e) = &self.ics_error {
            let _ = writeln!(o, "  {}: {e}", t("ICS 設定讀取失敗", "ICS settings unreadable"));
        }
        match &self.adapters {
            Err(e) => {
                let _ = writeln!(o, "  error: {e}");
            }
            Ok(list) => {
                for a in list.iter().filter(|a| a.kind != AdapterKind::Loopback) {
                    let _ = writeln!(
                        o,
                        "\n[{}] {}  ({})\n    {} {}  MAC {}  {}",
                        a.if_index,
                        a.name,
                        a.description,
                        t("狀態", "state"),
                        if a.up {
                            t("已連線", "up")
                        } else {
                            t("未連線", "down")
                        },
                        a.mac.as_deref().unwrap_or("-"),
                        format!("{:?}", a.kind).to_lowercase()
                    );
                    let ips: Vec<String> = a.ipv4.iter().map(|c| c.to_string()).collect();
                    let gws: Vec<String> = a.gateways.iter().map(|g| g.to_string()).collect();
                    let _ = writeln!(
                        o,
                        "    IPv4 {}  {} {}  DHCP {}",
                        if ips.is_empty() { "-".into() } else { ips.join(", ") },
                        t("閘道", "gateway"),
                        if gws.is_empty() { "-".into() } else { gws.join(", ") },
                        if a.dhcp_enabled {
                            t("用戶端", "client")
                        } else {
                            t("靜態", "static")
                        },
                    );
                    let _ = writeln!(
                        o,
                        "    ICS {}  {} {}{}",
                        match a.ics {
                            Some(IcsRole::Public) => "PUBLIC",
                            Some(IcsRole::Private) => "PRIVATE",
                            None => "-",
                        },
                        t("IPv4 轉送", "IPv4 forwarding"),
                        match a.forwarding {
                            Some(true) => t("開", "on"),
                            Some(false) => t("關", "off"),
                            None => "?",
                        },
                        if a.virtual_adapter {
                            t("  虛擬", "  virtual")
                        } else {
                            ""
                        }
                    );
                    if !a.dns.is_empty() {
                        let d: Vec<String> = a.dns.iter().map(|x| x.to_string()).collect();
                        let _ = writeln!(o, "    DNS {}", d.join(", "));
                    }
                    let b = self.blockers(a);
                    let verdict = if b.is_empty() {
                        t("可以", "allowed").to_string()
                    } else {
                        let r: Vec<&str> = b.iter().map(|x| x.describe(zh)).collect();
                        format!("{}（{}）", t("不可", "no"), r.join("、"))
                    };
                    let _ = writeln!(o, "    {}: {verdict}", t("可跑 DHCP", "DHCP server"));
                    if let Ok(n) = &self.neighbors {
                        for nb in n.iter().filter(|n| n.if_index == a.if_index) {
                            let _ = writeln!(o, "    {} {}  {}", t("鄰居", "neighbor"), nb.ip, nb.mac);
                        }
                    }
                }
            }
        }
        let _ = writeln!(o, "\n== {}", t("UDP 67（DHCP 伺服器埠）", "UDP 67 (DHCP server port)"));
        match &self.udp67 {
            Err(e) => {
                let _ = writeln!(o, "  error: {e}");
            }
            Ok(v) if v.is_empty() => {
                let _ = writeln!(o, "  {}", t("沒有程式佔用", "free"));
            }
            Ok(v) => {
                for p in v {
                    let _ = writeln!(
                        o,
                        "  {}:{}  PID {}  {}",
                        p.addr,
                        p.port,
                        p.pid,
                        p.process.as_deref().unwrap_or("?")
                    );
                }
            }
        }
        let _ = writeln!(o, "\n== NetNat");
        match &self.netnat {
            Err(e) => {
                let _ = writeln!(o, "  error: {e}");
            }
            Ok(v) if v.is_empty() => {
                let _ = writeln!(o, "  {}", t("沒有", "none"));
            }
            Ok(v) => {
                for n in v {
                    let _ = writeln!(o, "  {}  {}", n.name, n.internal_prefix);
                }
            }
        }
        o
    }
}

/// Why the service's DHCP server is not running although a managed mode is selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum DhcpWait {
    /// No adapter selected in the configuration.
    NotConfigured,
    /// The selected adapter is not present (unplugged USB adapter, renamed GUID…).
    AdapterNotFound,
    /// The adapter does not carry the configured host address (yet).
    AddressMismatch { expected: Ipv4Cidr, actual: Vec<Ipv4Cidr> },
    /// The adapter is not allowed to run a DHCP server.
    Blocked(Vec<Ineligible>),
    /// Reading the network state failed.
    ProbeFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum DhcpState {
    /// Mode is Off or ICS: nothing to run.
    #[default]
    Disabled,
    Waiting(DhcpWait),
    Running,
    /// Configuration or socket error; retried periodically.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseInfo {
    pub mac: String,
    pub ip: Ipv4Addr,
    /// Unix seconds.
    pub expires_at: u64,
    /// From the reservation, if any.
    pub label: Option<String>,
}

/// Something the user should look at while the server runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum DhcpWarning {
    /// A client should have renewed (T1 passed) but nothing arrived: a third-party firewall
    /// may drop the packets (GlassWire did on the user's PC, docs/research §13).
    RenewalOverdue { mac: String, since: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DhcpStatus {
    pub state: DhcpState,
    /// Name of the selected adapter, when found.
    pub adapter: Option<String>,
    pub host: Option<Ipv4Cidr>,
    /// The socket holds UDP 67 exclusively (false when another program has 0.0.0.0:67).
    pub exclusive: bool,
    pub received: u64,
    pub sent: u64,
    /// Unix seconds of the last DHCP packet received.
    pub last_received: Option<u64>,
    pub leases: Vec<LeaseInfo>,
    pub warnings: Vec<DhcpWarning>,
}

impl DhcpStatus {
    /// Plain-text summary for the terminal; times are shown relative to `now` (unix seconds).
    pub fn render(&self, now: u64) -> String {
        use std::fmt::Write;
        let mut o = String::new();
        let state = match &self.state {
            DhcpState::Disabled => "disabled (mode off / ICS)".to_string(),
            DhcpState::Running => format!(
                "running ({})",
                if self.exclusive { "exclusive" } else { "shared UDP 67" }
            ),
            DhcpState::Failed(e) => format!("failed: {e}"),
            DhcpState::Waiting(w) => match w {
                DhcpWait::NotConfigured => "waiting: no adapter selected".into(),
                DhcpWait::AdapterNotFound => "waiting: adapter not found".into(),
                DhcpWait::AddressMismatch { expected, actual } => {
                    let a: Vec<String> = actual.iter().map(|c| c.to_string()).collect();
                    format!("waiting: adapter has [{}], expected {expected}", a.join(", "))
                }
                DhcpWait::Blocked(b) => {
                    let r: Vec<&str> = b.iter().map(|x| x.describe(false)).collect();
                    format!("waiting: {}", r.join("; "))
                }
                DhcpWait::ProbeFailed(e) => format!("waiting: {e}"),
            },
        };
        let _ = writeln!(o, "state     {state}");
        if let Some(a) = &self.adapter {
            let host = self.host.map(|h| h.to_string()).unwrap_or_else(|| "-".into());
            let _ = writeln!(o, "adapter   {a}  {host}");
        }
        let _ = writeln!(
            o,
            "packets   received {}  sent {}  last {}",
            self.received,
            self.sent,
            self.last_received.map(|t| ago(now, t)).unwrap_or_else(|| "-".into())
        );
        for l in &self.leases {
            let _ = writeln!(
                o,
                "lease     {}  {}  {}{}",
                l.ip,
                l.mac,
                expires(now, l.expires_at),
                l.label.as_deref().map(|x| format!("  ({x})")).unwrap_or_default()
            );
        }
        for w in &self.warnings {
            match w {
                DhcpWarning::RenewalOverdue { mac, since } => {
                    let _ = writeln!(
                        o,
                        "WARNING   {mac} should have renewed {} but nothing arrived: a firewall may drop DHCP packets",
                        ago(now, *since)
                    );
                }
            }
        }
        o
    }
}

/// "42s", "9m 20s", "3h 5m", "2d 4h".
fn span(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {}s", s / 60, s % 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        s => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

fn ago(now: u64, t: u64) -> String {
    if t > now {
        format!("in {}", span(t - now))
    } else {
        format!("{} ago", span(now - t))
    }
}

fn expires(now: u64, t: u64) -> String {
    if t > now {
        format!("expires in {}", span(t - now))
    } else {
        format!("expired {} ago", span(now - t))
    }
}

/// Firewall rules and NetNat objects may only be created or removed when their name starts
/// with the product name (CLAUDE.md: never touch other software's network objects).
pub fn ours(name: &str) -> Result<(), String> {
    let p = crate::PRODUCT;
    if name.starts_with(p) && name.len() > p.len() {
        Ok(())
    } else {
        Err(format!(
            "refusing to touch '{name}': only objects named {p}* are managed"
        ))
    }
}

/// `aa-bb-cc-dd-ee-ff` from raw bytes (None for empty / all-zero).
pub fn format_mac(b: &[u8]) -> Option<String> {
    if b.is_empty() || b.iter().all(|&x| x == 0) {
        return None;
    }
    Some(b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nas_nic() -> Adapter {
        Adapter {
            if_index: 25,
            guid: "{X}".into(),
            name: "乙太網路 2".into(),
            description: "Marvell AQtion 10Gbit Network Adapter".into(),
            mac: Some("1C-69-7A-00-00-CE".into()),
            kind: AdapterKind::Ethernet,
            up: true,
            ipv4: vec!["192.168.137.1/24".parse().unwrap()],
            gateways: vec![],
            dhcp_enabled: false,
            dns: vec![],
            forwarding: Some(true),
            ics: Some(IcsRole::Private),
            virtual_adapter: false,
        }
    }

    fn ics_port() -> PortOwner {
        PortOwner {
            addr: "192.168.137.1".parse().unwrap(),
            port: 67,
            pid: 7140,
            process: Some("svchost.exe".into()),
        }
    }

    fn glasswire() -> PortOwner {
        PortOwner {
            addr: Ipv4Addr::UNSPECIFIED,
            port: 67,
            pid: 7564,
            process: Some("GWCtlSrv.exe".into()),
        }
    }

    #[test]
    fn user_pc_adapters() {
        let b = |a: &Adapter, known: bool, ports: &[PortOwner]| dhcp_blockers(a, known, ports, 1);
        // The NAS adapter with ICS on: blocked by ICS and by ICS's socket, both transient.
        let nas = nas_nic();
        let with_ics = b(&nas, true, &[ics_port(), glasswire()]);
        assert_eq!(with_ics, vec![Ineligible::IcsPrivate, Ineligible::OtherDhcpServer]);
        assert!(with_ics.iter().all(|x| x.is_transient()));

        // 2026-11-21 on the user's PC: the ICS roles could not be read (not elevated). The
        // adapter must still be refused, through both the unknown state and the socket.
        let mut unknown = nas.clone();
        unknown.ics = None;
        assert_eq!(
            b(&unknown, false, &[ics_port()]),
            vec![Ineligible::IcsUnknown, Ineligible::OtherDhcpServer]
        );

        // ICS off: GlassWire's wildcard socket and our own socket do not block.
        let mut off = nas.clone();
        off.ics = None;
        assert!(b(&off, true, &[glasswire()]).is_empty());
        let mut ours = ics_port();
        ours.pid = 1;
        assert!(b(&off, true, &[ours]).is_empty());

        // The office uplink must never qualify.
        let office = Adapter {
            if_index: 8,
            name: "乙太網路".into(),
            description: "Intel(R) Ethernet Controller (3) I225-LM".into(),
            ipv4: vec!["10.40.2.127/19".parse().unwrap()],
            gateways: vec!["10.40.31.254".parse().unwrap()],
            dhcp_enabled: true,
            ics: Some(IcsRole::Public),
            ..nas_nic()
        };
        let r = b(&office, true, &[]);
        assert!(r.contains(&Ineligible::HasGateway) && r.contains(&Ineligible::DhcpClient));
        assert!(!r.iter().all(|x| x.is_transient()));

        let wsl = Adapter {
            name: "vEthernet (WSL (Hyper-V firewall))".into(),
            description: "Hyper-V Virtual Ethernet Adapter".into(),
            ics: None,
            virtual_adapter: looks_virtual("vEthernet (WSL)", "Hyper-V Virtual Ethernet Adapter"),
            ..nas_nic()
        };
        assert_eq!(b(&wsl, true, &[]), vec![Ineligible::Virtual]);
        assert!(!looks_virtual("10G", "Marvell AQtion 10Gbit Network Adapter"));
    }

    #[test]
    fn only_our_names() {
        assert!(ours("NasLanManager-DHCP").is_ok());
        assert!(ours("NasLanManager").is_err());
        assert!(ours("cowork-vm-nat").is_err());
        assert!(ours("Docker").is_err());
    }

    #[test]
    fn cidr() {
        let c: Ipv4Cidr = "192.168.137.1/24".parse().unwrap();
        assert_eq!(c.network(), Ipv4Addr::new(192, 168, 137, 0));
        assert!(c.contains("192.168.137.92".parse().unwrap()));
        assert!(!c.contains("192.168.138.1".parse().unwrap()));
        let wsl: Ipv4Cidr = "172.29.224.1/20".parse().unwrap();
        assert!(wsl.overlaps(&"172.29.230.0/24".parse().unwrap()));
        assert!(!wsl.overlaps(&"172.16.0.0/24".parse().unwrap()));
        assert!("1.2.3.4/33".parse::<Ipv4Cidr>().is_err());
        assert_eq!(
            format_mac(&[0x1c, 0x69, 0x7a, 0x00, 0x00, 0xce]).unwrap(),
            "1C-69-7A-00-00-CE"
        );
        assert_eq!(format_mac(&[0; 6]), None);
    }

    #[test]
    fn report_renders() {
        let r = NetworkReport {
            adapters: Ok(vec![nas_nic()]),
            ics_error: None,
            udp67: Ok(vec![PortOwner {
                addr: Ipv4Addr::UNSPECIFIED,
                port: 67,
                pid: 4242,
                process: Some("GWCtlSrv.exe".into()),
            }]),
            netnat: Ok(vec![]),
            neighbors: Ok(vec![Neighbor {
                if_index: 25,
                ip: "192.168.137.92".parse().unwrap(),
                mac: "24-5E-BE-00-00-01".into(),
            }]),
        };
        let s = r.render(true);
        assert!(s.contains("ICS 正在這張網卡配發位址"), "{s}");
        assert!(s.contains("192.168.137.92"));
        assert!(s.contains("GWCtlSrv.exe"));
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<NetworkReport>(&json).unwrap(), r);
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;

    #[test]
    fn dhcp_times_are_relative() {
        let st = DhcpStatus {
            state: DhcpState::Running,
            exclusive: true,
            received: 1,
            sent: 1,
            last_received: Some(1000),
            leases: vec![LeaseInfo {
                ip: "192.168.137.92".parse().unwrap(),
                mac: "00:08:9b:12:34:56".into(),
                expires_at: 1000 + 600,
                label: Some("NAS".into()),
            }],
            ..Default::default()
        };
        let out = st.render(1000 + 40);
        assert!(out.contains("last 40s ago"), "{out}");
        assert!(out.contains("expires in 9m 20s  (NAS)"), "{out}");
        assert!(st.render(1000 + 7200).contains("expired 1h 50m ago"));
    }
}
