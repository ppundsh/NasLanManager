//! The time server (NTP, UDP) on the direct link's host address, for the NAS to set its
//! clock from this PC. Answers client requests only ([`nlm_core::ntp`]), only to senders on
//! the allow list (see [`crate::access`]), at most [`PER_SOURCE_PER_MINUTE`] per sender.
//!
//! Answers say whether this PC's clock is synchronised, read every [`CLOCK_EVERY`]: from
//! `w32tm /query /status`, or while Windows Time is stopped between its on-demand runs, from
//! its newest event in the System log (synchronised within 2 days). Without either (no
//! source, local CMOS clock, failures, unreadable) answers carry the alarm (stratum 16), so
//! the NAS does not take a wrong time.
//!
//! Windows Time (W32Time) is left alone. The socket is bound to the host address without
//! SO_EXCLUSIVEADDRUSE, so W32Time can still bind 0.0.0.0:123 for its own synchronisation;
//! requests to the host address come here (the more specific binding wins).

use crate::access::{Guard, Policy as Access, Verdict};
use crate::app::App;
use crate::now;
use log::{info, warn};
use nlm_core::config::AppConfig;
use nlm_core::smtp::{SmtpState, SyslogStatus};
use nlm_ipc::Event;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::{watch, Notify};
use tokio::task::JoinHandle;

const RECHECK: Duration = Duration::from_secs(5);
/// How often Windows Time's state is read while the server is on.
pub const CLOCK_EVERY: Duration = Duration::from_secs(60);
/// Requests answered per sender and minute (a client polls every 64 s or more; a burst of
/// 8 at start-up with `iburst`).
pub const PER_SOURCE_PER_MINUTE: u32 = 60;
/// Senders tracked for the rate limit.
const SOURCES_MAX: usize = 256;

#[derive(Clone, Default)]
pub struct NtpHandle {
    status: Arc<Mutex<SyslogStatus>>,
    nudge: Arc<Notify>,
    guard: Arc<Guard>,
    access: Arc<Mutex<Access>>,
    rate: Arc<Mutex<HashMap<IpAddr, (i64, u32)>>>,
}

impl NtpHandle {
    pub fn status(&self) -> SyslogStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    fn clock(&self) -> nlm_core::ntp::Clock {
        self.status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clock
            .unwrap_or_default()
    }

    /// Records the PC clock's state (used for every answer from now on).
    #[cfg(test)]
    fn set_clock(&self, c: nlm_core::ntp::Clock) {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clock = Some(c);
    }

    /// Within the rate limit for `ip` at `now` (seconds).
    fn allow(&self, ip: IpAddr, now: i64) -> bool {
        let mut r = self.rate.lock().unwrap_or_else(|p| p.into_inner());
        let minute = now / 60;
        if r.len() >= SOURCES_MAX && !r.contains_key(&ip) {
            r.retain(|_, (m, _)| *m == minute);
            if r.len() >= SOURCES_MAX {
                return false;
            }
        }
        let e = r.entry(ip).or_insert((minute, 0));
        if e.0 != minute {
            *e = (minute, 0);
        }
        e.1 += 1;
        e.1 <= PER_SOURCE_PER_MINUTE
    }
}

fn update(app: &App, h: &NtpHandle, f: impl FnOnce(&mut SyslogStatus)) {
    let changed = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        (*st != before).then(|| st.clone())
    };
    if let Some(st) = changed {
        let _ = app.event_sender().send(Event::Ntp(st));
    }
}

/// As [`update`] for counters a flood can drive: the event goes out at most once a second.
fn count(app: &App, h: &NtpHandle, f: impl FnOnce(&mut SyslogStatus)) {
    let st = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut st);
        st.clone()
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    if h.guard.status_due("NTP", now_ms) {
        let _ = app.event_sender().send(Event::Ntp(st));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    Off,
    NotManaged,
    Listen(SocketAddr, Access),
}

fn want(cfg: &AppConfig) -> Want {
    if !cfg.ntp.enabled {
        return Want::Off;
    }
    match cfg.ntp_port() {
        Some(port) => Want::Listen(
            SocketAddr::from((cfg.network.host_address, port)),
            Access::from_config(cfg),
        ),
        None => Want::NotManaged,
    }
}

/// "port in use" plus the programs bound to it, when they can be read.
fn bind_error(addr: SocketAddr, e: &std::io::Error) -> String {
    let owners = nlm_netcfg::udp_owners(addr.port())
        .map(|o| {
            o.iter()
                .map(|o| {
                    format!(
                        "{} (PID {}, {}:{})",
                        o.process.as_deref().unwrap_or("?"),
                        o.pid,
                        o.addr,
                        o.port
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if owners.is_empty() {
        format!("{addr}: {e}")
    } else {
        format!("{addr}: {e}; in use by {}", owners.join(", "))
    }
}

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> NtpHandle {
    let h = NtpHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut current: Option<(SocketAddr, JoinHandle<()>)> = None;
        let mut clock_read: Option<std::time::Instant> = None;
        update(&app, &h, |s| s.udp_only = true);
        loop {
            let cfg = app.config().await;
            let w = want(&cfg);
            if w != Want::Off && clock_read.is_none_or(|t| t.elapsed() >= CLOCK_EVERY) {
                clock_read = Some(std::time::Instant::now());
                let c = tokio::task::spawn_blocking(read_clock).await.unwrap_or_default();
                if h.status().clock != Some(c) {
                    info!("ntp: this PC's clock: {c:?}");
                }
                update(&app, &h, |s| s.clock = Some(c));
            }
            if let Want::Listen(_, a) = &w {
                *h.access.lock().unwrap_or_else(|p| p.into_inner()) = a.clone();
            }
            let addr = match &w {
                Want::Listen(addr, _) => Some(*addr),
                _ => None,
            };
            // A finished task is rebound (docs/security-review.zh-TW.md F3).
            let keep = matches!((&current, addr), (Some((a, t)), Some(b)) if *a == b && !t.is_finished());
            if !keep {
                if let Some((_, t)) = current.take() {
                    t.abort();
                    let _ = t.await;
                }
                match (&w, addr) {
                    (Want::Listen(..), Some(addr)) => match UdpSocket::bind(addr).await {
                        Ok(sock) => {
                            info!("ntp: answering on {addr} (UDP)");
                            current = Some((addr, tokio::spawn(recv_loop(app.clone(), h.clone(), sock))));
                            update(&app, &h, |s| {
                                s.state = SmtpState::Listening;
                                s.listen = Some(addr.to_string());
                            });
                        }
                        Err(e) => {
                            let msg = bind_error(addr, &e);
                            if !matches!(&h.status().state, SmtpState::Waiting(m) if *m == msg) {
                                warn!("ntp: cannot listen on {msg}");
                            }
                            update(&app, &h, |s| {
                                s.state = SmtpState::Waiting(msg);
                                s.listen = Some(addr.to_string());
                            });
                        }
                    },
                    _ => update(&app, &h, |s| {
                        s.state = if w == Want::Off {
                            SmtpState::Off
                        } else {
                            SmtpState::NotManaged
                        };
                        s.listen = None;
                    }),
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(RECHECK) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
        if let Some((_, t)) = current {
            t.abort();
        }
    });
    handle
}

/// Windows Time's state: `w32tm /query /status` while it runs; when it is stopped (it
/// starts on demand, synchronises and stops again), the newest Time-Service event in the
/// System log. Any failure is "not synchronised".
#[cfg(windows)]
fn read_clock() -> nlm_core::ntp::Clock {
    if let Some(out) = run_system32("w32tm.exe", &["/query", "/status"]) {
        return nlm_core::ntp::clock_from_w32tm(&out);
    }
    let query = "/q:*[System[Provider[@Name='Microsoft-Windows-Time-Service'] and \
                 (EventID=35 or EventID=37 or EventID=36 or EventID=47 or EventID=129 or EventID=134)]]";
    match run_system32("wevtutil.exe", &["qe", "System", query, "/c:1", "/rd:true", "/f:xml"]) {
        Some(xml) => nlm_core::ntp::clock_from_event(&xml, now()),
        None => nlm_core::ntp::Clock::Unsynced,
    }
}

/// Runs `%SystemRoot%\System32\<exe>` without a window (5 s at most); its output when it
/// exits with 0.
#[cfg(windows)]
fn run_system32(exe: &str, args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let path = std::path::Path::new(&root).join("System32").join(exe);
    let mut child = Command::new(path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    // The output is a few KB at most: it fits the pipe, so waiting first cannot block.
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => break,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(Some(_)) => return None,
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = Vec::new();
    child.stdout.take()?.take(64 * 1024).read_to_end(&mut out).ok()?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(not(windows))]
fn read_clock() -> nlm_core::ntp::Clock {
    nlm_core::ntp::Clock::Unsynced
}

fn since_epoch() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

async fn recv_loop(app: Arc<App>, h: NtpHandle, sock: UdpSocket) {
    // Room for one byte more than accepted: longer datagrams are seen as too long.
    let mut buf = [0u8; nlm_core::ntp::MAX_REQUEST + 1];
    loop {
        let (n, peer) = match sock.recv_from(&mut buf).await {
            Ok(x) => x,
            Err(_) => continue,
        };
        let received = since_epoch();
        let policy = h.access.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let v = h.guard.check(&policy, peer.ip());
        if v != Verdict::Allowed {
            count(&app, &h, |s| {
                s.refused += 1;
                s.last_refused = Some(format!("{}: {}", peer.ip(), v.describe()));
            });
            h.guard.report(&app, "NTP", peer.ip(), &v).await;
            continue;
        }
        if !h.allow(peer.ip(), now()) {
            count(&app, &h, |s| s.rate_limited += 1);
            continue;
        }
        match nlm_core::ntp::respond(&buf[..n], received, since_epoch(), h.clock()) {
            Ok(reply) => {
                if let Err(e) = sock.send_to(&reply, peer).await {
                    if h.guard.log_allowed("NTP", now()).0 {
                        info!("ntp: answering {peer}: {e}");
                    }
                    continue;
                }
                let t = now();
                count(&app, &h, |s| {
                    s.received += 1;
                    s.last_received = Some(t);
                });
            }
            Err(why) => {
                if h.guard.log_allowed("NTP", now()).0 {
                    info!("ntp: {peer}: ignored ({why:?})");
                }
                count(&app, &h, |s| s.filtered += 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn served(allow_local: bool) -> (Arc<App>, NtpHandle, SocketAddr, JoinHandle<()>) {
        let dir = std::env::temp_dir().join(format!(
            "nlm-ntp-{}-{}-{allow_local}",
            std::process::id(),
            since_epoch().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let h = NtpHandle::default();
        let mut c = AppConfig::default();
        c.senders.allow_local = allow_local;
        *h.access.lock().unwrap() = Access::from_config(&c);
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let task = tokio::spawn(recv_loop(app.clone(), h.clone(), sock));
        (app, h, addr, task)
    }

    async fn ask(client: &UdpSocket, addr: SocketAddr, p: &[u8]) -> Option<Vec<u8>> {
        client.send_to(p, addr).await.unwrap();
        let mut b = [0u8; 512];
        let n = tokio::time::timeout(Duration::from_millis(500), client.recv(&mut b))
            .await
            .ok()?
            .unwrap();
        Some(b[..n].to_vec())
    }

    /// An allowed client gets the time; control packets (mode 6/7) and other modes get
    /// nothing; senders off the allow list get nothing.
    #[tokio::test]
    async fn answers_allowed_clients_only() {
        let (_app, h, addr, task) = served(true).await;
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let req = nlm_core::ntp::request(since_epoch());
        let got = ask(&client, addr, &req).await.expect("an answer");
        assert_eq!(got.len(), nlm_core::ntp::PACKET_LEN);
        let r = nlm_core::ntp::read_reply(&got, &req, since_epoch()).unwrap();
        assert!(r.offset.abs() < 1.0, "{r:?}");
        let mut monlist = [0u8; 48];
        monlist[0] = (2 << 3) | 7;
        assert_eq!(ask(&client, addr, &monlist).await, None);
        let st = h.status();
        assert_eq!((st.received, st.filtered), (1, 1));
        task.abort();

        let (_app, h, addr, task) = served(false).await;
        assert_eq!(ask(&client, addr, &req).await, None);
        assert_eq!(h.status().refused, 1);
        task.abort();
    }

    /// The answer carries this PC's sync state as last read from Windows Time: unknown or
    /// unsynchronised → alarm (stratum 16); synchronised at stratum 2 → stratum 3.
    #[tokio::test]
    async fn answer_follows_the_pc_clock() {
        let (_app, h, addr, task) = served(true).await;
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let req = nlm_core::ntp::request(since_epoch());
        let r = nlm_core::ntp::read_reply(&ask(&client, addr, &req).await.unwrap(), &req, since_epoch()).unwrap();
        assert_eq!((r.leap, r.stratum), (3, 16), "not read yet: not synchronised");
        h.set_clock(nlm_core::ntp::Clock::Synced { stratum: 2 });
        let req = nlm_core::ntp::request(since_epoch());
        let r = nlm_core::ntp::read_reply(&ask(&client, addr, &req).await.unwrap(), &req, since_epoch()).unwrap();
        assert_eq!((r.leap, r.stratum), (0, 3));
        assert_eq!(h.status().clock, Some(nlm_core::ntp::Clock::Synced { stratum: 2 }));
        task.abort();
    }

    #[test]
    fn rate_limit_per_sender() {
        let h = NtpHandle::default();
        let a: IpAddr = "192.168.137.92".parse().unwrap();
        let b: IpAddr = "192.168.137.93".parse().unwrap();
        for _ in 0..PER_SOURCE_PER_MINUTE {
            assert!(h.allow(a, 600));
        }
        assert!(!h.allow(a, 659));
        assert!(h.allow(b, 659), "per sender");
        assert!(h.allow(a, 660), "next minute");
        // Many senders: the table stays bounded.
        for i in 0..(SOURCES_MAX as u32 * 2) {
            let _ = h.allow(IpAddr::from(std::net::Ipv4Addr::from(0x0a00_0000 + i)), 720);
        }
        assert!(h.rate.lock().unwrap().len() <= SOURCES_MAX);
    }
}
