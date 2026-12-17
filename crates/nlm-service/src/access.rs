//! Who may talk to the receivers, shared by SMTP and syslog.
//!
//! Defaults: only the devices with a fixed address in the DHCP settings (the NAS), and only
//! while their IP answers with their own MAC address (another device taking over the NAS's
//! address is refused). Repeated login failures lock an address out for a while. Refusals
//! are counted and reported in the notification center (at most once per hour per sender and
//! reason, so an attack cannot flood it).

use crate::app::App;
use crate::now;
use log::warn;
use nlm_core::config::{normalize_mac, AppConfig};
use nlm_core::notification::{NewNotification, Severity, Source};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Login failures (across connections) before an address is locked out.
pub const MAX_LOGIN_FAILURES: u32 = 5;
pub const FAILURE_WINDOW: Duration = Duration::from_secs(600);
pub const LOCKOUT: Duration = Duration::from_secs(900);
/// How long a neighbor-table answer is reused.
const NEIGHBOR_TTL: Duration = Duration::from_secs(5);
/// One notification per sender and reason per this period.
const REPORT_EVERY_SECS: i64 = 3600;
/// Refusal notifications per hour in all (spoofed UDP sources are free to vary): the rest
/// are only logged and counted (docs/security-review.zh-TW.md F5).
const REPORTS_PER_HOUR: u32 = 20;
/// Senders remembered for the throttle at most.
const REPORTED_MAX: usize = 4096;
/// Refusals logged per receiver and minute (the rest are counted, see Guard::log_allowed).
const LOG_PER_MINUTE: u32 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    NotListed,
    /// A fixed device's IP currently belongs to another MAC address.
    MacMismatch {
        expected: String,
        seen: String,
    },
    LockedOut,
    /// SNMP: the community string does not match.
    WrongCommunity,
    /// SNMPv3: user, security level, digest, time window or decryption failed.
    Snmpv3(nlm_core::usm::Refusal),
    /// SNMPv3 user name not the configured one: what came (escaped, short; empty for an
    /// engine discovery probe) and what is set.
    Snmpv3User {
        got: String,
        want: String,
    },
    /// Strict MAC checks: this PC does not know the sender's MAC address (no ARP answer).
    MacUnknown,
    /// Too many connections from this address (network protection).
    TooManyConnections,
}

impl Verdict {
    /// Signs of an attack rather than of a misconfigured or unknown sender.
    pub fn serious(&self) -> bool {
        matches!(
            self,
            Verdict::MacMismatch { .. }
                | Verdict::LockedOut
                | Verdict::Snmpv3(nlm_core::usm::Refusal::Replayed | nlm_core::usm::Refusal::NotInTimeWindow)
        )
    }

    /// For logs and notifications (zh-TW, the notification center's language).
    pub fn describe(&self) -> String {
        match self {
            Verdict::Allowed => "允許".into(),
            Verdict::NotListed => "不在允許的傳送者清單".into(),
            Verdict::MacMismatch { expected, seen } => {
                format!("MAC 位址不符（應為 {expected}，實際 {seen}）：可能有其他裝置冒用 NAS 的 IP")
            }
            Verdict::LockedOut => "登入失敗次數過多，暫時封鎖".into(),
            Verdict::WrongCommunity => "SNMP community 不符".into(),
            Verdict::Snmpv3(r) => snmpv3_text(*r).into(),
            Verdict::Snmpv3User { got, want } if got.is_empty() => format!(
                "SNMPv3 使用者名稱不符：收到空白名稱（設定為「{want}」）。這通常是引擎探索封包或 NAS 端的連線測試，不是 Trap；若真正的 Trap 也被拒，請確認 NAS 的「使用者名稱」"
            ),
            Verdict::Snmpv3User { got, want } => {
                format!("SNMPv3 使用者名稱不符：收到「{got}」，設定為「{want}」（大小寫需相同）")
            }
            Verdict::MacUnknown => "嚴格核對 MAC：查不到這個位址的 MAC（沒有回應 ARP），可能是偽造的來源".into(),
            Verdict::TooManyConnections => "連線過於頻繁（網路防護的連線速率限制）".into(),
        }
    }

    /// Wrong credentials (not the allow list).
    fn credentials(&self) -> bool {
        matches!(
            self,
            Verdict::WrongCommunity | Verdict::Snmpv3(_) | Verdict::Snmpv3User { .. }
        )
    }
}

pub fn snmpv3_text(r: nlm_core::usm::Refusal) -> &'static str {
    use nlm_core::usm::Refusal::*;
    match r {
        Malformed => "SNMPv3 訊息格式錯誤",
        SecurityModel => "SNMPv3：不是 USM 安全模式",
        UnknownUser => "SNMPv3 使用者名稱不符",
        Level => "SNMPv3 安全等級低於設定（未驗證或未加密）",
        NoKey => "SNMPv3：尚未設定密碼",
        WrongDigest => "SNMPv3 驗證失敗（驗證密碼或演算法不符），或訊息遭竄改",
        NotInTimeWindow => "SNMPv3：時間窗外的訊息（重送攻擊，或 NAS 重新開機後計數未增加）",
        Replayed => "SNMPv3：重複收到同一則訊息（重送攻擊）",
        Decryption => "SNMPv3 解密失敗（加密密碼或演算法不符）",
        UnsupportedLevel => "SNMPv3：訊息已加密或已驗證，但本機未設定對應的演算法",
        Inform => "SNMPv3 Inform 尚未支援，請在 NAS 改用 Trap",
    }
}

/// The allow list as configured (rebuilt when the configuration changes).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Policy {
    /// IP → expected MAC (lower-case colon form) when it is a fixed device.
    allowed: Vec<(Ipv4Addr, Option<String>)>,
    host: Option<Ipv4Addr>,
    allow_local: bool,
    verify_mac: bool,
    /// Network protection: no neighbor entry for a fixed device = refused.
    strict_mac: bool,
}

impl Policy {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let a = &cfg.senders;
        let mut allowed: Vec<(Ipv4Addr, Option<String>)> = Vec::new();
        if a.fixed_devices {
            for r in &cfg.network.dhcp.reservations {
                allowed.push((r.ip, normalize_mac(&r.mac)));
            }
        }
        for ip in &a.extra {
            if !allowed.iter().any(|(x, _)| x == ip) {
                allowed.push((*ip, None));
            }
        }
        Self {
            allowed,
            host: Some(cfg.network.host_address),
            allow_local: a.allow_local,
            verify_mac: a.verify_mac,
            strict_mac: cfg.guard.strict_mac,
        }
    }

    /// Whether `peer` may send. `mac_of` looks up the neighbor table (None = no entry: no
    /// evidence against the sender, e.g. a UDP datagram before any reply).
    pub fn check(&self, peer: IpAddr, mac_of: impl Fn(Ipv4Addr) -> Option<String>) -> Verdict {
        let v4 = match peer {
            IpAddr::V4(v) => v,
            IpAddr::V6(v) => match v.to_ipv4_mapped() {
                Some(v4) => v4,
                None if v.is_loopback() => Ipv4Addr::LOCALHOST,
                None => return Verdict::NotListed,
            },
        };
        if v4.is_loopback() || Some(v4) == self.host {
            return if self.allow_local {
                Verdict::Allowed
            } else {
                Verdict::NotListed
            };
        }
        let Some((_, expected)) = self.allowed.iter().find(|(ip, _)| *ip == v4) else {
            return Verdict::NotListed;
        };
        if let (true, Some(expected)) = (self.verify_mac, expected) {
            match mac_of(v4).and_then(|m| normalize_mac(&m)) {
                Some(seen) if seen != *expected => {
                    return Verdict::MacMismatch {
                        expected: expected.clone(),
                        seen,
                    }
                }
                None if self.strict_mac => return Verdict::MacUnknown,
                _ => {}
            }
        }
        Verdict::Allowed
    }
}

/// Runtime state: neighbor cache, login failures, report throttle.
#[derive(Default)]
pub struct Guard {
    neighbors: Mutex<HashMap<Ipv4Addr, (Instant, Option<String>)>>,
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    locked: Mutex<HashMap<IpAddr, Instant>>,
    reported: Mutex<HashMap<(IpAddr, &'static str, String), i64>>,
    /// Connections per minute per address (network protection).
    connections: Mutex<Option<nlm_core::guard::RateLimiter>>,
    /// (hour start, notifications in it, serious ones in it) for [`REPORTS_PER_HOUR`]:
    /// serious refusals have a budget of their own, so a flood of minor ones (spoofed
    /// senders) cannot hide them (docs/security-review.zh-TW.md L3).
    budget: Mutex<(i64, u32, u32)>,
    /// receiver → (minute start, lines logged in it, lines left out) for [`LOG_PER_MINUTE`].
    log_gate: Mutex<HashMap<&'static str, (i64, u32, u64)>>,
    /// receiver → last status event (ms), see [`Guard::status_due`].
    status_sent: Mutex<HashMap<&'static str, i64>>,
}

impl Guard {
    /// Neighbor-table MAC for `ip` (cached briefly).
    pub fn mac_of(&self, ip: Ipv4Addr) -> Option<String> {
        self.mac_lookup(ip, false)
    }

    /// As [`Guard::mac_of`]; with `resolve`, an address missing from the table is asked for
    /// with ARP (blocks up to a second). Answers, "none" included, are cached for
    /// NEIGHBOR_TTL, so a flood of spoofed datagrams causes at most one ARP query per
    /// address and period.
    fn mac_lookup(&self, ip: Ipv4Addr, resolve: bool) -> Option<String> {
        if let Some((at, mac)) = self.neighbors.lock().unwrap_or_else(|p| p.into_inner()).get(&ip) {
            if at.elapsed() < NEIGHBOR_TTL {
                return mac.clone();
            }
        }
        let mut mac = nlm_netcfg::neighbor_mac(ip);
        if mac.is_none() && resolve {
            if let Some(idx) = crate::guard::link() {
                mac = nlm_netcfg::resolve_neighbor(idx, ip);
            }
        }
        let mut c = self.neighbors.lock().unwrap_or_else(|p| p.into_inner());
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(ip, (Instant::now(), mac.clone()));
        mac
    }

    pub fn check(&self, policy: &Policy, peer: IpAddr) -> Verdict {
        if self.is_locked(peer) {
            return Verdict::LockedOut;
        }
        // Strict: ask with ARP before refusing.
        policy.check(peer, |ip| self.mac_lookup(ip, policy.strict_mac))
    }

    /// A new TCP connection from `peer`, within the per-address connection rate (network
    /// protection). Refusals are counted for the protection page.
    pub fn admit_connection(&self, peer: IpAddr) -> bool {
        let limit = crate::guard::config().connections_per_minute;
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut c = self.connections.lock().unwrap_or_else(|p| p.into_inner());
        let r = c.get_or_insert_with(|| nlm_core::guard::RateLimiter::new(60_000, limit, 4096));
        r.set_limit(limit);
        let ok = r.allow(&peer.to_string(), ms);
        if !ok {
            crate::guard::connection_refused();
        }
        ok
    }

    fn is_locked(&self, peer: IpAddr) -> bool {
        let mut l = self.locked.lock().unwrap_or_else(|p| p.into_inner());
        match l.get(&peer) {
            Some(until) if *until > Instant::now() => true,
            Some(_) => {
                l.remove(&peer);
                false
            }
            None => false,
        }
    }

    /// Counts a failed login; true when the address is now locked out.
    pub fn login_failed(&self, peer: IpAddr) -> bool {
        let mut f = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        let e = f.entry(peer).or_insert((0, Instant::now()));
        if e.1.elapsed() > FAILURE_WINDOW {
            *e = (0, Instant::now());
        }
        e.0 += 1;
        if e.0 >= MAX_LOGIN_FAILURES {
            f.remove(&peer);
            self.locked
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(peer, Instant::now() + LOCKOUT);
            return true;
        }
        false
    }

    /// Whether this refusal should go to the notification center now.
    fn should_report(&self, peer: IpAddr, receiver: &'static str, v: &Verdict, now: i64) -> bool {
        let key = (peer, receiver, format!("{v:?}"));
        let mut r = self.reported.lock().unwrap_or_else(|p| p.into_inner());
        if r.len() > 1000 {
            r.retain(|_, t| now - *t < REPORT_EVERY_SECS);
        }
        if r.len() >= REPORTED_MAX {
            r.clear();
        }
        if r.get(&key).is_some_and(|t| now - *t < REPORT_EVERY_SECS) {
            return false;
        }
        let mut b = self.budget.lock().unwrap_or_else(|p| p.into_inner());
        if now - b.0 >= REPORT_EVERY_SECS {
            *b = (now, 0, 0);
        }
        let used = if v.serious() { &mut b.2 } else { &mut b.1 };
        if *used >= REPORTS_PER_HOUR {
            return false;
        }
        *used += 1;
        r.insert(key, now);
        true
    }

    /// Whether a refusal may be logged now: at most [`LOG_PER_MINUTE`] lines per receiver
    /// and minute. The second value is how many the previous minute left out (logged once
    /// with the first line of the next minute).
    pub fn log_allowed(&self, receiver: &'static str, now: i64) -> (bool, u64) {
        let minute = now - now.rem_euclid(60);
        let mut g = self.log_gate.lock().unwrap_or_else(|p| p.into_inner());
        let e = g.entry(receiver).or_insert((minute, 0, 0));
        let mut left_out = 0;
        if e.0 != minute {
            left_out = e.2;
            *e = (minute, 0, 0);
        }
        if e.1 < LOG_PER_MINUTE {
            e.1 += 1;
            (true, left_out)
        } else {
            e.2 += 1;
            (false, left_out)
        }
    }

    /// Whether a receiver's status may be pushed to the control center now (at most once a
    /// second): a flood of refusals must not become a flood of events.
    pub fn status_due(&self, receiver: &'static str, now_ms: i64) -> bool {
        let mut s = self.status_sent.lock().unwrap_or_else(|p| p.into_inner());
        let due = s.get(receiver).is_none_or(|t| now_ms - *t >= 1000);
        if due {
            s.insert(receiver, now_ms);
        }
        due
    }

    /// Logs a refusal (budgeted) and, throttled, reports it in the notification center.
    pub async fn report(&self, app: &App, receiver: &'static str, peer: IpAddr, v: &Verdict) {
        let t = now();
        match self.log_allowed(receiver, t) {
            (true, 0) => warn!("{receiver}: refused {peer}: {v:?}"),
            (true, n) => warn!("{receiver}: refused {peer}: {v:?} ({n} more refusals in the last minute not logged)"),
            (false, _) => {}
        }
        if !self.should_report(peer, receiver, v, t) {
            return;
        }
        let severity = if v.serious() {
            Severity::Error
        } else {
            Severity::Warning
        };
        let n = NewNotification {
            source: Source::System,
            origin: format!("NasLanManager ({receiver})"),
            severity,
            title: format!("已拒絕來自 {peer} 的 {receiver} 連線"),
            body: if v.credentials() {
                format!(
                    "{}\n\n請確認 NAS 與「設定 → SNMP Trap」的 community、v3 使用者、演算法與密碼一致。同一來源與原因一小時內只通知一次。",
                    v.describe()
                )
            } else {
                format!(
                    "{}\n\n若這是你的裝置，請在「設定 → 通知接收 → 允許的傳送者」加入它。同一來源與原因一小時內只通知一次。",
                    v.describe()
                )
            },
            tags: vec!["security".into(), receiver.to_lowercase()],
            raw: None,
            dedupe_key: Some(format!("refused:{receiver}:{peer}:{v:?}")),
            received_at: t,
        };
        if let Err(e) = app.ingest(n.clamp()).await {
            warn!("{receiver}: reporting a refusal failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::config::{NetworkMode, Reservation};

    fn cfg() -> AppConfig {
        let mut c = AppConfig::default();
        c.network.mode = NetworkMode::ManagedWithNat;
        c.network.host_address = Ipv4Addr::new(192, 168, 137, 1);
        c.network.dhcp.reservations.push(Reservation {
            mac: "00-08-9B-12-34-56".into(),
            ip: Ipv4Addr::new(192, 168, 137, 92),
            label: "NAS".into(),
        });
        c
    }

    const NAS: &str = "192.168.137.92";

    /// A flood of refused datagrams (spoofed senders) writes a bounded number of log lines
    /// per receiver and minute, then one line with how many were left out; it cannot rotate
    /// the service log away.
    #[test]
    fn refusal_logging_is_budgeted() {
        let g = Guard::default();
        let logged = (0..1000).filter(|_| g.log_allowed("SNMP", 60).0).count();
        assert_eq!(logged, LOG_PER_MINUTE as usize);
        // Another receiver has its own budget.
        assert!(g.log_allowed("Syslog", 60).0);
        // The next minute: allowed again, with the count left out of the last one.
        assert_eq!(g.log_allowed("SNMP", 120), (true, 1000 - LOG_PER_MINUTE as u64));
        assert_eq!(g.log_allowed("SNMP", 121), (true, 0));
    }

    /// Status pushed to the control center at most once a second per receiver.
    #[test]
    fn refusal_status_events_are_throttled() {
        let g = Guard::default();
        assert!(g.status_due("SNMP", 10_000));
        assert!(!g.status_due("SNMP", 10_500));
        assert!(g.status_due("Syslog", 10_500));
        assert!(g.status_due("SNMP", 11_000));
    }

    #[test]
    fn defaults_only_the_nas_with_its_mac() {
        let p = Policy::from_config(&cfg());
        let none = |_| None;
        let right = |_| Some("00-08-9B-12-34-56".to_string());
        let wrong = |_| Some("AA-BB-CC-DD-EE-FF".to_string());
        assert_eq!(p.check(NAS.parse().unwrap(), right), Verdict::Allowed);
        assert_eq!(p.check(NAS.parse().unwrap(), none), Verdict::Allowed, "no evidence");
        assert!(matches!(
            p.check(NAS.parse().unwrap(), wrong),
            Verdict::MacMismatch { .. }
        ));
        assert_eq!(p.check("192.168.137.50".parse().unwrap(), none), Verdict::NotListed);
        assert_eq!(
            p.check("192.168.137.1".parse().unwrap(), none),
            Verdict::NotListed,
            "this PC"
        );
        assert_eq!(p.check("127.0.0.1".parse().unwrap(), none), Verdict::NotListed);
        assert_eq!(p.check("::1".parse().unwrap(), none), Verdict::NotListed);
    }

    /// Network protection: strict MAC checks refuse a fixed device without a neighbor entry.
    #[test]
    fn strict_mac_refuses_unknown_macs() {
        let mut c = cfg();
        c.guard.strict_mac = true;
        let p = Policy::from_config(&c);
        assert_eq!(p.check(NAS.parse().unwrap(), |_| None), Verdict::MacUnknown);
        let right = |_| Some("00-08-9B-12-34-56".to_string());
        assert_eq!(p.check(NAS.parse().unwrap(), right), Verdict::Allowed);
        c.senders.verify_mac = false;
        assert_eq!(
            Policy::from_config(&c).check(NAS.parse().unwrap(), |_| None),
            Verdict::Allowed
        );
    }

    #[test]
    fn options() {
        let mut c = cfg();
        c.senders.allow_local = true;
        c.senders.verify_mac = false;
        c.senders.extra = vec![Ipv4Addr::new(192, 168, 137, 50)];
        let p = Policy::from_config(&c);
        let wrong = |_| Some("AA-BB-CC-DD-EE-FF".to_string());
        assert_eq!(p.check("192.168.137.1".parse().unwrap(), wrong), Verdict::Allowed);
        assert_eq!(p.check(NAS.parse().unwrap(), wrong), Verdict::Allowed, "MAC check off");
        assert_eq!(p.check("192.168.137.50".parse().unwrap(), wrong), Verdict::Allowed);
        c.senders.fixed_devices = false;
        let p = Policy::from_config(&c);
        assert_eq!(p.check(NAS.parse().unwrap(), wrong), Verdict::NotListed);
    }

    #[test]
    fn lockout_and_report_throttle() {
        let g = Guard::default();
        let peer: IpAddr = NAS.parse().unwrap();
        for _ in 0..MAX_LOGIN_FAILURES - 1 {
            assert!(!g.login_failed(peer));
        }
        assert!(g.login_failed(peer));
        assert_eq!(g.check(&Policy::from_config(&cfg()), peer), Verdict::LockedOut);
        let v = Verdict::NotListed;
        assert!(g.should_report(peer, "SMTP", &v, 1000));
        assert!(!g.should_report(peer, "SMTP", &v, 1000 + 60));
        assert!(g.should_report(peer, "Syslog", &v, 1000 + 60), "per receiver");
        assert!(g.should_report(peer, "SMTP", &v, 1000 + REPORT_EVERY_SECS));
    }

    /// F5: thousands of (spoofed) senders give at most REPORTS_PER_HOUR notifications.
    #[test]
    fn refusal_reports_have_a_global_budget() {
        let g = Guard::default();
        let v = Verdict::NotListed;
        let n = (0..5000u32)
            .filter(|i| g.should_report(IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i)), "Syslog", &v, 10))
            .count();
        assert_eq!(n, REPORTS_PER_HOUR as usize);
        assert!(g.reported.lock().unwrap().len() <= REPORTED_MAX);
        // L3: the flood has not used up the budget of serious refusals.
        let mismatch = Verdict::MacMismatch {
            expected: "aa".into(),
            seen: "bb".into(),
        };
        assert!(g.should_report("10.1.1.1".parse().unwrap(), "Syslog", &mismatch, 10));
        assert!(g.should_report("10.9.9.9".parse().unwrap(), "Syslog", &v, 10 + REPORT_EVERY_SECS));
    }
}
