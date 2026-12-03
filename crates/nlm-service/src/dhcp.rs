//! DHCP server for the direct NAS link (CLAUDE.md §5, docs/research §13).
//!
//! Runs on its own thread with a blocking socket. It only serves when a managed mode is
//! selected and the configured adapter passes every check (`dhcp_blockers`, configured host
//! address present); otherwise it reports why it waits and checks again every 15 s. This
//! module never changes the network configuration itself.
//!
//! Must run inside the service (LocalSystem): on the user's PC another program (GlassWire,
//! SYSTEM) holds 0.0.0.0:67 and Windows refuses UDP 67 to any other account (WSAEACCES).

use log::{debug, info, warn};
use nlm_core::config::{NetworkConfig, NetworkMode};
use nlm_core::net::{Adapter, DhcpState, DhcpStatus, DhcpWait, DhcpWarning, Ipv4Cidr, LeaseInfo, NetworkReport};
use nlm_dhcp::pool::{Lease, LeaseState, Pool};
use nlm_dhcp::server::{process_datagram, ServerParams};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often the adapter is checked again while waiting / while serving.
const RECHECK: Duration = Duration::from_secs(15);
/// While the adapter is down or lacks the address (cable, adapter restart after a mode
/// switch), the cheap adapter list is polled this often instead.
const FAST_RECHECK: Duration = Duration::from_secs(2);
/// A renewal this late after T1 raises [`DhcpWarning::RenewalOverdue`].
const OVERDUE_GRACE_SECS: u64 = 120;

/// The parts of the system the server needs (real: `nlm-netcfg`; tests: fakes).
pub trait NetOps: Send + 'static {
    /// Full report (adapters with ICS roles, UDP 67 owners); used while waiting.
    fn report(&self) -> NetworkReport;
    /// Adapters only (cheap); used while serving.
    fn adapters(&self) -> Result<Vec<Adapter>, String>;
    /// Socket on `ip:67` of the adapter; `bool` = exclusive.
    fn bind(&self, ip: Ipv4Addr, if_index: u32) -> std::io::Result<(UdpSocket, bool)>;
}

/// The real system.
pub struct SystemNet;

impl NetOps for SystemNet {
    fn report(&self) -> NetworkReport {
        nlm_netcfg::probe()
    }
    fn adapters(&self) -> Result<Vec<Adapter>, String> {
        nlm_netcfg::adapters()
    }
    fn bind(&self, ip: Ipv4Addr, if_index: u32) -> std::io::Result<(UdpSocket, bool)> {
        nlm_netcfg::dhcp_socket(ip, if_index)
    }
}

/// Handle kept by the service.
#[derive(Clone)]
pub struct DhcpHandle {
    tx: Sender<Msg>,
    status: Arc<Mutex<DhcpStatus>>,
}

enum Msg {
    /// (configuration, rebind even when unchanged)
    Config(NetworkConfig, bool),
    Stop,
}

impl DhcpHandle {
    pub fn status(&self) -> DhcpStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// A new configuration; a running server keeps its socket when the network part is the
    /// same.
    pub fn reconfigure(&self, cfg: NetworkConfig) {
        let _ = self.tx.send(Msg::Config(cfg, false));
    }

    /// Re-evaluates the adapter and rebinds now (after the network was changed).
    pub fn recheck(&self, cfg: NetworkConfig) {
        let _ = self.tx.send(Msg::Config(cfg, true));
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

pub struct Options {
    pub leases_path: PathBuf,
    /// Where replies go; tests point it at their own socket.
    pub reply_to: SocketAddr,
    /// Called whenever the status changes (state, leases, warnings).
    pub on_change: Box<dyn Fn(&DhcpStatus) + Send>,
}

impl Options {
    pub fn new(leases_path: PathBuf, on_change: Box<dyn Fn(&DhcpStatus) + Send>) -> Self {
        Self {
            leases_path,
            reply_to: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, 68)),
            on_change,
        }
    }
}

pub fn start(net: impl NetOps, cfg: NetworkConfig, opts: Options) -> DhcpHandle {
    let (tx, rx) = channel();
    let status = Arc::new(Mutex::new(DhcpStatus::default()));
    let handle = DhcpHandle {
        tx,
        status: status.clone(),
    };
    std::thread::Builder::new()
        .name("dhcp".into())
        .spawn(move || Runtime { net, opts, status, rx }.run(cfg))
        .expect("spawn dhcp thread");
    handle
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What the server needs once the adapter qualifies.
struct Ready {
    adapter: Adapter,
    host: Ipv4Cidr,
    params: ServerParams,
}

/// Checks the configured adapter against the report. Err = why we wait.
pub fn evaluate(cfg: &NetworkConfig, report: &NetworkReport) -> Result<(Adapter, Ipv4Cidr), DhcpWait> {
    let Some(id) = cfg.interface_id.as_deref() else {
        return Err(DhcpWait::NotConfigured);
    };
    let list = report.adapters.as_ref().map_err(|e| DhcpWait::ProbeFailed(e.clone()))?;
    let a = list
        .iter()
        .find(|a| a.guid.eq_ignore_ascii_case(id))
        .ok_or(DhcpWait::AdapterNotFound)?;
    let blockers = report.blockers(a);
    if !blockers.is_empty() {
        return Err(DhcpWait::Blocked(blockers));
    }
    let want = Ipv4Cidr {
        addr: cfg.host_address,
        prefix: cfg.prefix_len,
    };
    if !a.ipv4.contains(&want) {
        return Err(DhcpWait::AddressMismatch {
            expected: want,
            actual: a.ipv4.clone(),
        });
    }
    Ok((a.clone(), want))
}

/// Router / DNS options: only in the WinNAT mode. DNS: configured servers, else those of the
/// uplink adapters (up, with a default gateway).
pub fn params_for(cfg: &NetworkConfig, host: Ipv4Addr, adapters: &[Adapter]) -> ServerParams {
    if cfg.mode != NetworkMode::ManagedWithNat {
        return ServerParams::default();
    }
    let mut dns = cfg.nat_dns.clone();
    if dns.is_empty() {
        for a in adapters.iter().filter(|a| a.up && !a.gateways.is_empty()) {
            for d in &a.dns {
                if !dns.contains(d) {
                    dns.push(*d);
                }
            }
        }
    }
    ServerParams {
        routers: vec![host],
        dns,
    }
}

struct Runtime<N: NetOps> {
    net: N,
    opts: Options,
    status: Arc<Mutex<DhcpStatus>>,
    rx: Receiver<Msg>,
}

enum Next {
    Recheck,
    Reconfigure(NetworkConfig),
    Stop,
}

impl<N: NetOps> Runtime<N> {
    fn set(&self, f: impl FnOnce(&mut DhcpStatus)) {
        let mut st = self.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        if *st != before {
            (self.opts.on_change)(&st);
        }
    }

    /// Waits for a message up to `d`.
    fn wait(&self, d: Duration) -> Next {
        match self.rx.recv_timeout(d) {
            Ok(Msg::Config(c, _)) => Next::Reconfigure(c),
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => Next::Stop,
            Err(RecvTimeoutError::Timeout) => Next::Recheck,
        }
    }

    fn run(self, mut cfg: NetworkConfig) {
        loop {
            let next = match cfg.mode {
                NetworkMode::Off | NetworkMode::Ics => {
                    self.set(|s| *s = DhcpStatus::default());
                    // Nothing to check until the configuration changes.
                    self.wait(Duration::from_secs(3600))
                }
                NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat => match self.prepare(&cfg) {
                    Ok(ready) => self.serve(&cfg, ready),
                    Err(next) => next,
                },
            };
            match next {
                Next::Recheck => {}
                Next::Reconfigure(c) => cfg = c,
                Next::Stop => break,
            }
        }
    }

    fn prepare(&self, cfg: &NetworkConfig) -> Result<Ready, Next> {
        let report = self.net.report();
        match evaluate(cfg, &report) {
            Ok((adapter, host)) => {
                let all = report.adapters.as_deref().unwrap_or(&[]);
                let params = params_for(cfg, host.addr, all);
                Ok(Ready { adapter, host, params })
            }
            Err(why) => {
                let transient = matches!(&why, DhcpWait::AdapterNotFound | DhcpWait::AddressMismatch { .. })
                    || matches!(&why, DhcpWait::Blocked(b) if b.contains(&nlm_core::net::Ineligible::Down)
                    || b.contains(&nlm_core::net::Ineligible::NoIpv4));
                let name = cfg.interface_id.as_ref().and_then(|id| {
                    report
                        .adapters
                        .as_ref()
                        .ok()
                        .and_then(|l| l.iter().find(|a| a.guid.eq_ignore_ascii_case(id)))
                        .map(|a| a.name.clone())
                });
                self.set(|s| {
                    s.state = DhcpState::Waiting(why);
                    s.adapter = name;
                    s.host = None;
                });
                if transient {
                    Err(self.wait_for_adapter(cfg))
                } else {
                    Err(self.wait(RECHECK))
                }
            }
        }
    }

    /// Polls the cheap adapter list until the adapter is up with the configured address (or
    /// 15 s passed); a configuration message ends the wait at once.
    fn wait_for_adapter(&self, cfg: &NetworkConfig) -> Next {
        let want = Ipv4Cidr {
            addr: cfg.host_address,
            prefix: cfg.prefix_len,
        };
        let start = Instant::now();
        loop {
            match self.wait(FAST_RECHECK) {
                Next::Recheck => {}
                other => return other,
            }
            let ready = self.net.adapters().is_ok_and(|l| {
                l.iter().any(|a| {
                    cfg.interface_id
                        .as_deref()
                        .is_some_and(|id| a.guid.eq_ignore_ascii_case(id))
                        && a.up
                        && a.ipv4.contains(&want)
                })
            });
            if ready || start.elapsed() >= RECHECK {
                return Next::Recheck;
            }
        }
    }

    fn load_leases(&self) -> Vec<Lease> {
        std::fs::read(&self.opts.leases_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_leases(&self, pool: &Pool) {
        let bound: Vec<&Lease> = pool.leases().filter(|l| l.state == LeaseState::Bound).collect();
        match serde_json::to_vec_pretty(&bound) {
            Ok(b) => {
                if let Err(e) = std::fs::write(&self.opts.leases_path, b) {
                    warn!("saving leases: {e}");
                }
            }
            Err(e) => warn!("saving leases: {e}"),
        }
    }

    fn lease_infos(cfg: &NetworkConfig, pool: &Pool) -> Vec<LeaseInfo> {
        let mut v: Vec<LeaseInfo> = pool
            .leases()
            .filter(|l| l.state == LeaseState::Bound)
            .map(|l| LeaseInfo {
                mac: l.mac.clone(),
                ip: l.ip,
                expires_at: l.expires_at,
                label: cfg
                    .dhcp
                    .reservations
                    .iter()
                    .find(|r| nlm_core::config::normalize_mac(&r.mac).as_deref() == Some(l.mac.as_str()))
                    .map(|r| r.label.clone())
                    .filter(|s| !s.is_empty()),
            })
            .collect();
        v.sort_by_key(|l| u32::from(l.ip));
        v
    }

    /// Clients that should have renewed by now (T1 + grace) but stayed silent.
    fn overdue(pool: &Pool, last_seen: &std::collections::HashMap<String, u64>, now: u64) -> Vec<DhcpWarning> {
        let lease = pool.lease_secs() as u64;
        pool.leases()
            .filter(|l| l.state == LeaseState::Bound && l.expires_at > now)
            .filter_map(|l| {
                let t1 = l.expires_at.saturating_sub(lease) + lease / 2;
                let seen = last_seen.get(&l.mac).copied().unwrap_or(0);
                (now > t1 + OVERDUE_GRACE_SECS && seen < t1).then(|| DhcpWarning::RenewalOverdue {
                    mac: l.mac.clone(),
                    since: t1,
                })
            })
            .collect()
    }

    fn serve(&self, cfg: &NetworkConfig, ready: Ready) -> Next {
        let mut pool = match Pool::new(&cfg.dhcp, ready.host.addr, ready.host.prefix) {
            Ok(p) => p,
            Err(e) => {
                self.set(|s| s.state = DhcpState::Failed(format!("address pool: {e}")));
                return self.wait(RECHECK);
            }
        };
        let now = unix_now();
        pool.restore(self.load_leases(), now);
        let (sock, exclusive) = match self.net.bind(ready.host.addr, ready.adapter.if_index) {
            Ok(v) => v,
            Err(e) => {
                let owners = self
                    .net
                    .report()
                    .udp67
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|o| o.addr == ready.host.addr || o.addr.is_unspecified())
                    .map(|o| format!("{} PID {} {}", o.addr, o.pid, o.process.unwrap_or_else(|| "?".into())))
                    .collect::<Vec<_>>();
                let msg = if owners.is_empty() {
                    format!("bind {}:67: {e}", ready.host.addr)
                } else {
                    format!("bind {}:67: {e} (UDP 67: {})", ready.host.addr, owners.join(", "))
                };
                warn!("{msg}");
                self.set(|s| s.state = DhcpState::Failed(msg));
                // WSAEADDRNOTAVAIL: the address is still being checked for duplicates right
                // after it was set; it becomes usable within seconds.
                return self.wait(if e.raw_os_error() == Some(10049) {
                    FAST_RECHECK
                } else {
                    RECHECK
                });
            }
        };
        let _ = sock.set_read_timeout(Some(Duration::from_secs(1)));
        info!(
            "serving on {} {} ({})",
            ready.adapter.name,
            ready.host,
            if exclusive { "exclusive" } else { "shared" }
        );
        self.set(|s| {
            s.state = DhcpState::Running;
            s.adapter = Some(ready.adapter.name.clone());
            s.host = Some(ready.host);
            s.exclusive = exclusive;
            s.leases = Self::lease_infos(cfg, &pool);
            s.warnings.clear();
        });

        let mut last_seen = std::collections::HashMap::new();
        // Network protection: DHCP rate limits and the starvation guard (limits re-read for
        // every packet, so a change applies at once).
        use nlm_core::guard::RateLimiter;
        let mut all_rate = RateLimiter::new(1000, 0, 1);
        let mut mac_rate = RateLimiter::new(1000, 0, 4096);
        let mut new_macs = RateLimiter::new(60_000, 0, 1);
        let mut last_check = Instant::now();
        let mut buf = [0u8; 1500];
        loop {
            match self.rx.try_recv() {
                // Every configuration save nudges the server: only a changed network section
                // rebinds (a rebind is a moment without a socket, and lost DISCOVERs).
                Ok(Msg::Config(c, false)) if c == *cfg => {}
                Ok(Msg::Config(c, _)) => return Next::Reconfigure(c),
                Ok(Msg::Stop) => return Next::Stop,
                Err(_) => {}
            }
            match sock.recv_from(&mut buf) {
                Ok((n, from)) => {
                    let now = unix_now();
                    let g = crate::guard::config();
                    let ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    all_rate.set_limit(g.dhcp_rate);
                    mac_rate.set_limit(g.dhcp_rate_per_mac);
                    new_macs.set_limit(g.dhcp_new_macs_per_minute);
                    let raw_mac = nlm_core::guard::dhcp_raw_mac(&buf[..n]).unwrap_or_default();
                    let known = cfg
                        .dhcp
                        .reservations
                        .iter()
                        .any(|r| nlm_core::guard::mac_key(&r.mac) == raw_mac)
                        || cfg
                            .dhcp
                            .allowed_macs
                            .iter()
                            .any(|m| nlm_core::guard::mac_key(m) == raw_mac)
                        || pool.leases().any(|l| nlm_core::guard::mac_key(&l.mac) == raw_mac);
                    // L4: a known device (reservation, allowed list, lease) is limited per MAC
                    // only, so a flood of made-up MACs cannot lock the NAS out; unknown ones
                    // also share the global and the new-device budget. Checked in this order
                    // so that a dropped packet does not use up the later budgets.
                    let admitted = mac_rate.allow(&raw_mac, ms)
                        && (known || (all_rate.allow("all", ms) && new_macs.allow("new", ms)));
                    if !admitted {
                        crate::guard::dhcp_dropped();
                        continue;
                    }
                    // One malformed packet must not stop the server (F3): a panic is logged and
                    // the packet dropped.
                    let o = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        process_datagram(&mut pool, &ready.params, &buf[..n], now)
                    })) {
                        Ok(o) => o,
                        Err(_) => {
                            warn!("dhcp: a packet from {from} could not be handled (dropped)");
                            continue;
                        }
                    };
                    // Answered packets at info; the rest (a flood) only at debug (L4).
                    if o.reply.is_some() {
                        info!("{} (from {from})", o.log.replace('\n', " | "));
                    } else {
                        debug!("{} (from {from})", o.log.replace('\n', " | "));
                    }
                    if let (Some(server), true) = (o.foreign_server, g.rogue_dhcp_alert) {
                        crate::guard::found(nlm_core::guard::Finding::RogueDhcp {
                            server,
                            client: o.client.clone().unwrap_or_else(|| raw_mac.clone()),
                        });
                    }
                    if let Some(mac) = &o.client {
                        // Only devices that hold a lease matter for "overdue"; bounded (L4).
                        if pool.leases().any(|l| &l.mac == mac) {
                            if last_seen.len() >= 4096 && !last_seen.contains_key(mac) {
                                last_seen.retain(|m, _| pool.leases().any(|l| &l.mac == m));
                            }
                            last_seen.insert(mac.clone(), now);
                        }
                    }
                    let mut sent = false;
                    if let Some(reply) = &o.reply {
                        match sock.send_to(reply, self.opts.reply_to) {
                            Ok(_) => sent = true,
                            Err(e) => warn!("send: {e}"),
                        }
                    }
                    self.save_leases(&pool);
                    let leases = Self::lease_infos(cfg, &pool);
                    let warnings = Self::overdue(&pool, &last_seen, now);
                    self.set(|s| {
                        s.received += 1;
                        s.sent += u64::from(sent);
                        s.last_received = Some(now);
                        s.leases = leases;
                        s.warnings = warnings;
                    });
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => {
                    // Adapter reset, address removed…: start over.
                    warn!("receive: {e}");
                    return Next::Recheck;
                }
            }
            if last_check.elapsed() >= RECHECK {
                last_check = Instant::now();
                // Cheap check: the adapter still carries our address.
                let still = self
                    .net
                    .adapters()
                    .map(|l| {
                        l.iter()
                            .any(|a| a.if_index == ready.adapter.if_index && a.up && a.ipv4.contains(&ready.host))
                    })
                    .unwrap_or(false);
                if !still {
                    info!("{} lost {}; stopping", ready.adapter.name, ready.host);
                    return Next::Recheck;
                }
                let warnings = Self::overdue(&pool, &last_seen, unix_now());
                let leases = Self::lease_infos(cfg, &pool);
                self.set(|s| {
                    s.warnings = warnings;
                    s.leases = leases;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dhcproto::v4::{DhcpOption, Flags, Message, MessageType, Opcode};
    use dhcproto::{Decodable, Decoder, Encodable, Encoder};
    use nlm_core::config::{DhcpConfig, Reservation};
    use nlm_core::net::{AdapterKind, IcsRole, Ineligible};
    use std::sync::atomic::{AtomicU32, Ordering};

    const NAS: [u8; 6] = [0x00, 0x08, 0x9b, 0x12, 0x34, 0x56];

    fn adapter(ics: Option<IcsRole>) -> Adapter {
        Adapter {
            if_index: 22,
            guid: "{NAS-LINK}".into(),
            name: "10G".into(),
            description: "test".into(),
            mac: None,
            kind: AdapterKind::Ethernet,
            up: true,
            ipv4: vec!["127.0.0.1/8".parse().unwrap()],
            gateways: vec![],
            dhcp_enabled: false,
            dns: vec![],
            forwarding: None,
            ics,
            virtual_adapter: false,
        }
    }

    fn uplink() -> Adapter {
        Adapter {
            if_index: 8,
            guid: "{UP}".into(),
            name: "乙太網路".into(),
            ipv4: vec!["10.40.2.127/19".parse().unwrap()],
            gateways: vec!["10.40.31.254".parse().unwrap()],
            dhcp_enabled: true,
            dns: vec!["8.8.4.4".parse().unwrap(), "8.8.8.8".parse().unwrap()],
            ..adapter(None)
        }
    }

    fn report(ics: Option<IcsRole>) -> NetworkReport {
        NetworkReport {
            adapters: Ok(vec![adapter(ics), uplink()]),
            ics_error: None,
            udp67: Ok(vec![]),
            netnat: Ok(vec![]),
            neighbors: Ok(vec![]),
        }
    }

    fn cfg(mode: NetworkMode) -> NetworkConfig {
        NetworkConfig {
            mode,
            interface_id: Some("{nas-link}".into()),
            host_address: Ipv4Addr::new(127, 0, 0, 1),
            prefix_len: 8,
            dhcp: DhcpConfig {
                range_start: Ipv4Addr::new(127, 0, 0, 100),
                range_end: Ipv4Addr::new(127, 0, 0, 199),
                lease_secs: 600,
                whitelist_only: true,
                allowed_macs: vec![],
                reservations: vec![Reservation {
                    mac: "00:08:9b:12:34:56".into(),
                    ip: Ipv4Addr::new(127, 0, 0, 92),
                    label: "QNAP".into(),
                }],
            },
            nat_dns: vec![],
        }
    }

    #[test]
    fn evaluate_follows_the_rules() {
        let c = cfg(NetworkMode::ManagedOnly);
        assert!(evaluate(&c, &report(None)).is_ok());
        assert_eq!(
            evaluate(&c, &report(Some(IcsRole::Private))).unwrap_err(),
            DhcpWait::Blocked(vec![Ineligible::IcsPrivate])
        );
        let mut other = c.clone();
        other.host_address = Ipv4Addr::new(127, 0, 0, 2);
        assert!(matches!(
            evaluate(&other, &report(None)),
            Err(DhcpWait::AddressMismatch { .. })
        ));
        let mut none = c.clone();
        none.interface_id = None;
        assert_eq!(evaluate(&none, &report(None)).unwrap_err(), DhcpWait::NotConfigured);
        let mut gone = c;
        gone.interface_id = Some("{X}".into());
        assert_eq!(evaluate(&gone, &report(None)).unwrap_err(), DhcpWait::AdapterNotFound);
    }

    #[test]
    fn nat_mode_hands_out_router_and_uplink_dns() {
        let r = report(None);
        let all = r.adapters.as_deref().unwrap();
        let p = params_for(&cfg(NetworkMode::ManagedWithNat), Ipv4Addr::new(127, 0, 0, 1), all);
        assert_eq!(p.routers, vec![Ipv4Addr::new(127, 0, 0, 1)]);
        assert_eq!(p.dns.len(), 2);
        assert!(params_for(&cfg(NetworkMode::ManagedOnly), Ipv4Addr::LOCALHOST, all)
            .routers
            .is_empty());
        let mut own = cfg(NetworkMode::ManagedWithNat);
        own.nat_dns = vec![Ipv4Addr::new(1, 1, 1, 1)];
        assert_eq!(
            params_for(&own, Ipv4Addr::LOCALHOST, all).dns,
            vec![Ipv4Addr::new(1, 1, 1, 1)]
        );
    }

    /// Binds 127.0.0.1:<free port> instead of :67; remembers the port for the test.
    struct FakeNet {
        port: Arc<AtomicU32>,
        ics: Arc<Mutex<Option<IcsRole>>>,
    }

    impl NetOps for FakeNet {
        fn report(&self) -> NetworkReport {
            report(*self.ics.lock().unwrap())
        }
        fn adapters(&self) -> Result<Vec<Adapter>, String> {
            self.report().adapters
        }
        fn bind(&self, ip: Ipv4Addr, _if_index: u32) -> std::io::Result<(UdpSocket, bool)> {
            let s = UdpSocket::bind((ip, 0))?;
            self.port.store(s.local_addr()?.port() as u32, Ordering::SeqCst);
            Ok((s, true))
        }
    }

    fn packet(kind: MessageType, requested: Option<Ipv4Addr>, server: Option<Ipv4Addr>) -> Vec<u8> {
        let mut m = Message::new_with_id(
            0xabcd,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            &NAS,
        );
        m.set_opcode(Opcode::BootRequest);
        m.set_flags(Flags::default().set_broadcast());
        m.opts_mut().insert(DhcpOption::MessageType(kind));
        if let Some(ip) = requested {
            m.opts_mut().insert(DhcpOption::RequestedIpAddress(ip));
        }
        if let Some(ip) = server {
            m.opts_mut().insert(DhcpOption::ServerIdentifier(ip));
        }
        let mut b = Vec::new();
        m.encode(&mut Encoder::new(&mut b)).unwrap();
        b
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Adversarial: a DHCP starvation flood (thousands of made-up MACs) and a rogue server
    /// seen in a client's REQUEST, against the running server.
    #[test]
    fn starvation_flood_is_limited_and_rogue_servers_are_noticed() {
        let dir = std::env::temp_dir().join(format!("nlm-dhcp-flood-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = Arc::new(AtomicU32::new(0));
        let opts = Options {
            leases_path: dir.join("leases.json"),
            reply_to: client.local_addr().unwrap(),
            on_change: Box::new(|_| {}),
        };
        let net = FakeNet {
            port: port.clone(),
            ics: Arc::new(Mutex::new(None)),
        };
        let mut c = cfg(NetworkMode::ManagedWithNat);
        c.dhcp.whitelist_only = false;
        crate::guard::set_config(nlm_core::guard::GuardConfig::default());
        let h = start(net, c.clone(), opts);
        wait_until("running", || h.status().state == DhcpState::Running);
        let server = SocketAddr::from(([127, 0, 0, 1], port.load(Ordering::SeqCst) as u16));
        let before = crate::guard::config();
        for i in 0..2000u32 {
            let mut p = packet(MessageType::Discover, None, None);
            p[28..34].copy_from_slice(&[0x02, 0, (i >> 16) as u8, (i >> 8) as u8, i as u8, 1]);
            let _ = client.send_to(&p, server);
        }
        // A REQUEST naming another server.
        let rogue = packet(
            MessageType::Request,
            Some(Ipv4Addr::new(127, 0, 0, 92)),
            Some(Ipv4Addr::new(127, 0, 0, 254)),
        );
        std::thread::sleep(Duration::from_millis(1100));
        client.send_to(&rogue, server).unwrap();
        wait_until("flood handled", || h.status().received > 0);
        std::thread::sleep(Duration::from_millis(500));
        let st = h.status();
        // At most one minute's worth of new MACs got an offer; the rest were dropped.
        assert!(
            st.received <= (before.dhcp_rate as u64) * 3 + 5,
            "rate limit: {} handled",
            st.received
        );
        assert!(
            st.leases.len() <= before.dhcp_new_macs_per_minute as usize + 1,
            "{}",
            st.leases.len()
        );
        let queued = std::mem::take(&mut *crate::guard::queue_for_tests());
        assert!(
            queued
                .iter()
                .any(|f| matches!(f, nlm_core::guard::Finding::RogueDhcp { .. })),
            "{queued:?}"
        );
        h.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serves_the_nas_end_to_end() {
        let dir = std::env::temp_dir().join(format!("nlm-dhcp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let leases_path = dir.join("leases.json");
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let port = Arc::new(AtomicU32::new(0));
        let ics = Arc::new(Mutex::new(None));
        let changes = Arc::new(AtomicU32::new(0));
        let ch = changes.clone();
        let opts = Options {
            leases_path: leases_path.clone(),
            reply_to: client.local_addr().unwrap(),
            on_change: Box::new(move |_| {
                ch.fetch_add(1, Ordering::SeqCst);
            }),
        };
        let net = FakeNet {
            port: port.clone(),
            ics: ics.clone(),
        };
        let h = start(net, cfg(NetworkMode::ManagedWithNat), opts);
        wait_until("running", || h.status().state == DhcpState::Running);
        assert_eq!(h.status().adapter.as_deref(), Some("10G"));
        let server = SocketAddr::from(([127, 0, 0, 1], port.load(Ordering::SeqCst) as u16));

        let mut buf = [0u8; 1500];
        client
            .send_to(&packet(MessageType::Discover, None, None), server)
            .unwrap();
        let n = client.recv(&mut buf).unwrap();
        let offer = Message::decode(&mut Decoder::new(&buf[..n])).unwrap();
        assert_eq!(offer.opts().msg_type(), Some(MessageType::Offer));
        assert_eq!(offer.yiaddr(), Ipv4Addr::new(127, 0, 0, 92));
        assert!(
            offer.opts().get(dhcproto::v4::OptionCode::Router).is_some(),
            "NAT mode sends a router"
        );

        let req = packet(
            MessageType::Request,
            Some(Ipv4Addr::new(127, 0, 0, 92)),
            Some(Ipv4Addr::LOCALHOST),
        );
        client.send_to(&req, server).unwrap();
        let n = client.recv(&mut buf).unwrap();
        let ack = Message::decode(&mut Decoder::new(&buf[..n])).unwrap();
        assert_eq!(ack.opts().msg_type(), Some(MessageType::Ack));
        wait_until("lease in status", || h.status().leases.len() == 1);
        let st = h.status();
        assert_eq!(st.leases[0].label.as_deref(), Some("QNAP"));
        assert_eq!((st.received, st.sent), (2, 2));
        assert!(changes.load(Ordering::SeqCst) >= 3);
        // Persisted for the next start.
        let saved: Vec<Lease> = serde_json::from_slice(&std::fs::read(&leases_path).unwrap()).unwrap();
        assert_eq!(saved.len(), 1);

        // ICS comes back on that adapter: the server stops on the next full check. Here a
        // reconfiguration forces that check right away.
        *ics.lock().unwrap() = Some(IcsRole::Private);
        h.recheck(cfg(NetworkMode::ManagedWithNat));
        wait_until("waiting for ICS", || {
            matches!(h.status().state, DhcpState::Waiting(DhcpWait::Blocked(_)))
        });

        h.reconfigure(cfg(NetworkMode::Off));
        wait_until("disabled", || h.status().state == DhcpState::Disabled);
        h.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overdue_renewal_is_reported() {
        let c = cfg(NetworkMode::ManagedOnly);
        let mut pool = Pool::new(&c.dhcp, Ipv4Addr::LOCALHOST, 8).unwrap();
        let mac = "00:08:9b:12:34:56";
        pool.request(mac, Ipv4Addr::new(127, 0, 0, 92), 1_000).unwrap();
        let mut seen = std::collections::HashMap::new();
        seen.insert(mac.to_string(), 1_000);
        // T1 = 1_300; within the grace period nothing is reported.
        assert!(Runtime::<FakeNet>::overdue(&pool, &seen, 1_400).is_empty());
        let w = Runtime::<FakeNet>::overdue(&pool, &seen, 1_500);
        assert_eq!(
            w,
            vec![DhcpWarning::RenewalOverdue {
                mac: mac.into(),
                since: 1_300
            }]
        );
        // It renewed after T1: fine.
        seen.insert(mac.to_string(), 1_310);
        assert!(Runtime::<FakeNet>::overdue(&pool, &seen, 1_500).is_empty());
    }
}
