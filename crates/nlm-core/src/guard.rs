//! Network protection on the direct link (docs/security-review.zh-TW.md, "網路防護"):
//! settings, rate limiting, and the analysis behind the ARP watch. Platform-neutral; the
//! service feeds it packets and neighbor tables.
//!
//! What a Windows host can and cannot do: it cannot drop other devices' ARP or DHCP frames on
//! the wire (that needs a managed switch). It can refuse and rate-limit what reaches its own
//! services, pin the NAS's MAC in its own neighbor table, and detect and report spoofing.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;

/// The protection settings. Defaults: everything without side effects on.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GuardConfig {
    /// DHCP packets per second from the link before the rest are dropped (0 = no limit).
    pub dhcp_rate: u32,
    /// DHCP packets per second from one MAC address.
    pub dhcp_rate_per_mac: u32,
    /// New MAC addresses (not reserved, allowed or leased) per minute: DHCP starvation.
    pub dhcp_new_macs_per_minute: u32,
    /// Report another DHCP server on the link (seen in clients' requests): DHCP spoofing.
    pub rogue_dhcp_alert: bool,
    /// Watch the link's neighbor table: a fixed device's IP with another MAC (ARP spoofing),
    /// unknown devices, one MAC with several addresses (dynamic ARP inspection, detection).
    pub arp_watch: bool,
    /// Report devices that are not in the DHCP settings.
    pub unknown_device_alert: bool,
    /// Permanent neighbor entries for the fixed devices: this PC ignores ARP replies that
    /// claim their addresses. Side effect: a replaced NAS network card needs its new MAC
    /// in the DHCP settings first.
    pub arp_pin: bool,
    /// Receivers: refuse a sender whose MAC this PC does not know yet (it asks with ARP
    /// first). Side effect: a first datagram can be lost while the NAS does not answer ARP.
    pub strict_mac: bool,
    /// Receivers: connections per minute from one address before refusing (0 = no limit).
    pub connections_per_minute: u32,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            dhcp_rate: 50,
            dhcp_rate_per_mac: 10,
            dhcp_new_macs_per_minute: 10,
            rogue_dhcp_alert: true,
            arp_watch: true,
            unknown_device_alert: true,
            arp_pin: false,
            strict_mac: false,
            connections_per_minute: 120,
        }
    }
}

impl GuardConfig {
    /// Why these values cannot be used (English, for errors).
    pub fn issue(&self) -> Option<&'static str> {
        if self.dhcp_rate > 10_000 || self.dhcp_rate_per_mac > 10_000 {
            Some("DHCP rate: at most 10000 per second")
        } else if self.dhcp_new_macs_per_minute > 10_000 {
            Some("new MAC addresses: at most 10000 per minute")
        } else if self.connections_per_minute > 100_000 {
            Some("connections: at most 100000 per minute")
        } else {
            None
        }
    }
}

/// Fixed-window counters per key (one window of `window_ms`). Keys are dropped when the
/// table grows past `max_keys`, oldest window first, so a flood of keys stays bounded.
#[derive(Debug)]
pub struct RateLimiter {
    window_ms: u64,
    limit: u32,
    max_keys: usize,
    counts: HashMap<String, (u64, u32)>,
}

impl RateLimiter {
    pub fn new(window_ms: u64, limit: u32, max_keys: usize) -> Self {
        Self {
            window_ms: window_ms.max(1),
            limit,
            max_keys: max_keys.max(1),
            counts: HashMap::new(),
        }
    }

    /// Counts one event for `key`; false when over the limit (a limit of 0 allows all).
    pub fn allow(&mut self, key: &str, now_ms: u64) -> bool {
        if self.limit == 0 {
            return true;
        }
        let window = now_ms / self.window_ms;
        if !self.counts.contains_key(key) && self.counts.len() >= self.max_keys {
            self.counts.retain(|_, (w, _)| *w == window);
            if self.counts.len() >= self.max_keys {
                // Still full in this very window: a key flood. Count it against everyone.
                return false;
            }
        }
        let e = self.counts.entry(key.to_string()).or_insert((window, 0));
        if e.0 != window {
            *e = (window, 0);
        }
        e.1 = e.1.saturating_add(1);
        e.1 <= self.limit
    }

    pub fn set_limit(&mut self, limit: u32) {
        self.limit = limit;
    }
}

/// The MAC address (aa:bb:cc:dd:ee:ff) of a raw DHCP message, read without decoding it.
pub fn dhcp_raw_mac(b: &[u8]) -> Option<String> {
    if b.len() < 34 || b[1] != 1 || b[2] != 6 {
        return None;
    }
    Some(
        b[28..34]
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
    )
}

/// "AA-BB-…" / "aa:bb:…" → "aa:bb:…".
pub fn mac_key(mac: &str) -> String {
    mac.trim().to_ascii_lowercase().replace('-', ":")
}

/// One thing the ARP watch found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Finding {
    /// A fixed device's address answers with another MAC: ARP spoofing or an IP conflict.
    Spoofed {
        ip: Ipv4Addr,
        expected: String,
        seen: String,
    },
    /// A device that is not in the DHCP settings.
    Unknown { ip: Ipv4Addr, mac: String },
    /// One MAC with several addresses on the link.
    ManyAddresses { mac: String, ips: Vec<Ipv4Addr> },
    /// A client asked another DHCP server (its address).
    RogueDhcp { server: Ipv4Addr, client: String },
}

impl Finding {
    /// The same finding again (for throttling notifications).
    pub fn key(&self) -> String {
        match self {
            Finding::Spoofed { ip, seen, .. } => format!("spoof:{ip}:{seen}"),
            Finding::Unknown { mac, .. } => format!("unknown:{mac}"),
            Finding::ManyAddresses { mac, .. } => format!("many:{mac}"),
            Finding::RogueDhcp { server, .. } => format!("rogue:{server}"),
        }
    }

    /// Notification title and body (zh-TW, the notification center's language).
    pub fn describe(&self) -> (String, String) {
        match self {
            Finding::Spoofed { ip, expected, seen } => (
                format!("直連網路：{ip} 的 MAC 位址不符"),
                format!(
                    "{ip} 應為 {expected}，目前回應的是 {seen}。可能有裝置冒用 NAS 的位址（ARP 欺騙），或發生 IP 衝突。來自這個位址的通知在核對 MAC 時會被拒絕。"
                ),
            ),
            Finding::Unknown { ip, mac } => (
                format!("直連網路：發現未登記的裝置 {mac}"),
                format!("{mac}（{ip}）不在 DHCP 設定的固定位址或允許清單中。若是你的裝置，請到「直連網路」加入。"),
            ),
            Finding::ManyAddresses { mac, ips } => (
                format!("直連網路：{mac} 使用多個位址"),
                format!(
                    "同一個 MAC 位址同時使用 {}。可能是裝置有多個 IP，也可能是有人冒用位址。",
                    ips.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("、")
                ),
            ),
            Finding::RogueDhcp { server, client } => (
                format!("直連網路：發現其他 DHCP 伺服器 {server}"),
                format!(
                    "{client} 向 {server} 索取位址，表示直連網路上還有另一台 DHCP 伺服器（可能是偽造的 DHCP 伺服器，或 NAS 的 DHCP 服務被開啟）。這台電腦的 DHCP 不受影響，但 NAS 可能拿到錯誤的位址或閘道。"
                ),
            ),
        }
    }

    /// Error (spoofing) or warning.
    pub fn serious(&self) -> bool {
        matches!(self, Finding::Spoofed { .. } | Finding::RogueDhcp { .. })
    }
}

/// What the link's neighbor table shows, against the configuration.
/// `entries`: (ip, mac) of the link; `fixed`: (ip, mac) reservations; `known`: other MACs
/// that belong here (allowed MACs, leases); `host`: this PC's address.
pub fn inspect(
    entries: &[(Ipv4Addr, String)],
    fixed: &[(Ipv4Addr, String)],
    known: &[String],
    host: Ipv4Addr,
    unknown_alert: bool,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut by_mac: HashMap<String, Vec<Ipv4Addr>> = HashMap::new();
    for (ip, mac) in entries {
        let mac = mac_key(mac);
        if *ip == host || mac == "00:00:00:00:00:00" {
            continue;
        }
        by_mac.entry(mac.clone()).or_default().push(*ip);
        if let Some((_, expected)) = fixed.iter().find(|(f, _)| f == ip) {
            let expected = mac_key(expected);
            if expected != mac {
                out.push(Finding::Spoofed {
                    ip: *ip,
                    expected,
                    seen: mac.clone(),
                });
            }
            continue;
        }
        let listed = fixed.iter().any(|(_, m)| mac_key(m) == mac) || known.iter().any(|k| mac_key(k) == mac);
        if unknown_alert && !listed {
            out.push(Finding::Unknown { ip: *ip, mac });
        }
    }
    for (mac, mut ips) in by_mac {
        if ips.len() > 1 {
            ips.sort();
            out.push(Finding::ManyAddresses { mac, ips });
        }
    }
    out.sort_by_key(|f| f.key());
    out
}

/// Recent findings for the status page, newest last, bounded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardStatus {
    /// (unix seconds, finding).
    pub recent: VecDeque<(i64, Finding)>,
    /// DHCP packets dropped by the rate limits, starvation guard included.
    pub dhcp_dropped: u64,
    /// Connections refused by the per-address connection limit.
    pub connections_refused: u64,
    /// Neighbor entries pinned now (ip, mac).
    pub pinned: Vec<(Ipv4Addr, String)>,
    /// Last problem pinning (Windows error).
    pub pin_error: Option<String>,
}

pub const GUARD_RECENT_MAX: usize = 50;

impl GuardStatus {
    pub fn record(&mut self, t: i64, f: Finding) {
        self.recent.push_back((t, f));
        while self.recent.len() > GUARD_RECENT_MAX {
            self.recent.pop_front();
        }
    }
}

/// Remembers when each finding was last reported, so one finding is reported once per
/// `every` seconds; bounded.
#[derive(Debug, Default)]
pub struct Throttle {
    seen: HashMap<String, i64>,
}

impl Throttle {
    pub fn due(&mut self, key: &str, now: i64, every: i64) -> bool {
        if self.seen.len() > 2048 {
            self.seen.retain(|_, t| now - *t < every);
            if self.seen.len() > 2048 {
                self.seen.clear();
            }
        }
        match self.seen.get(key) {
            Some(t) if now - *t < every => false,
            _ => {
                self.seen.insert(key.to_string(), now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limits_per_key_and_floods() {
        let mut r = RateLimiter::new(1000, 3, 4);
        assert!((0..3).all(|_| r.allow("a", 10)));
        assert!(!r.allow("a", 20));
        assert!(r.allow("a", 1010), "next window");
        // Five different keys in one window: the table is full, the fifth is refused.
        for k in ["b", "c", "d"] {
            assert!(r.allow(k, 1020));
        }
        assert!(!r.allow("e", 1030));
        assert!(r.allow("e", 2030), "old windows are dropped");
        let mut off = RateLimiter::new(1000, 0, 1);
        assert!((0..100).all(|i| off.allow(&i.to_string(), 0)));
    }

    #[test]
    fn raw_mac_and_keys() {
        let mut b = vec![0u8; 300];
        b[1] = 1;
        b[2] = 6;
        b[28..34].copy_from_slice(&[0, 8, 0x9b, 0x12, 0x34, 0x56]);
        assert_eq!(dhcp_raw_mac(&b).as_deref(), Some("00:08:9b:12:34:56"));
        assert_eq!(dhcp_raw_mac(&b[..20]), None);
        assert_eq!(mac_key("00-08-9B-12-34-56"), "00:08:9b:12:34:56");
    }

    #[test]
    fn arp_watch_findings() {
        let nas = Ipv4Addr::new(192, 168, 137, 92);
        let host = Ipv4Addr::new(192, 168, 137, 1);
        let fixed = vec![(nas, "00-08-9B-12-34-56".to_string())];
        // All fine.
        let ok = vec![
            (nas, "00-08-9b-12-34-56".to_string()),
            (host, "11-11-11-11-11-11".into()),
        ];
        assert!(inspect(&ok, &fixed, &[], host, true).is_empty());
        // The NAS address with another MAC, and that MAC also on a second address.
        let bad = vec![
            (nas, "AA-BB-CC-DD-EE-FF".to_string()),
            (Ipv4Addr::new(192, 168, 137, 50), "AA-BB-CC-DD-EE-FF".to_string()),
        ];
        let f = inspect(&bad, &fixed, &[], host, true);
        assert!(f
            .iter()
            .any(|x| matches!(x, Finding::Spoofed { seen, .. } if seen == "aa:bb:cc:dd:ee:ff")));
        assert!(f.iter().any(|x| matches!(x, Finding::Unknown { .. })));
        assert!(f
            .iter()
            .any(|x| matches!(x, Finding::ManyAddresses { ips, .. } if ips.len() == 2)));
        // Unknown devices only when asked; known MACs are not unknown.
        let other = vec![(Ipv4Addr::new(192, 168, 137, 60), "22-22-22-22-22-22".to_string())];
        assert!(inspect(&other, &fixed, &[], host, false).is_empty());
        assert!(inspect(&other, &fixed, &["22:22:22:22:22:22".into()], host, true).is_empty());
        assert!(f.iter().all(|x| !x.describe().0.is_empty()));
    }

    #[test]
    fn throttle_and_status_are_bounded() {
        let mut t = Throttle::default();
        assert!(t.due("a", 0, 60));
        assert!(!t.due("a", 30, 60));
        assert!(t.due("a", 61, 60));
        let mut s = GuardStatus::default();
        for i in 0..200 {
            s.record(
                i,
                Finding::Unknown {
                    ip: Ipv4Addr::LOCALHOST,
                    mac: i.to_string(),
                },
            );
        }
        assert_eq!(s.recent.len(), GUARD_RECENT_MAX);
        assert_eq!(GuardConfig::default().issue(), None);
    }
}
