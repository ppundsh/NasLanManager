//! The syslog receiver (M4): UDP and TCP on the direct link's host address while the link is
//! managed and the receiver is on. Lines at or above the minimum severity become notifications
//! (rate-limited: a NAS can log a lot), the rest are only counted.
//!
//! Only allowed senders are accepted (see [`crate::access`]). With TLS on (RFC 5425), only TCP
//! over TLS is offered, with the receivers' certificate.
//!
//! Parses RFC 3164 ("<PRI>Mmm dd hh:mm:ss host tag[pid]: text") and RFC 5424
//! ("<PRI>1 time host app procid msgid [sd] text"); TCP accepts newline-delimited and
//! octet-counted framing (RFC 6587).

use crate::access::{Guard, Policy as Access, Verdict};
use crate::app::App;
use crate::now;
use log::{info, warn};
use nlm_core::config::AppConfig;
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_core::smtp::{SmtpState, SyslogStatus};
use nlm_ipc::Event;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinHandle;

const MAX_CONNECTIONS: usize = 8;
const MAX_FRAME: usize = 64 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// A started frame must be complete within this.
const FRAME_TIMEOUT: Duration = Duration::from_secs(30);
const RECHECK: Duration = Duration::from_secs(5);
/// Notifications per minute; more are dropped (and counted).
const RATE_PER_MINUTE: u32 = 30;

/// A parsed syslog line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Severity 0 (emergency) … 7 (debug); None when the line had no PRI.
    pub severity: Option<u8>,
    pub host: Option<String>,
    pub app: Option<String>,
    pub text: String,
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn nil(s: &str) -> Option<String> {
    (s != "-" && !s.is_empty()).then(|| s.to_string())
}

/// Splits off the first space-separated token.
fn token(s: &str) -> (&str, &str) {
    match s.find(' ') {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    }
}

pub fn parse(line: &str) -> Message {
    let line = line.trim_end_matches(['\r', '\n', '\0']);
    let (pri, rest) = match line.strip_prefix('<').and_then(|r| r.split_once('>')) {
        Some((p, r)) if p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()) => match p.parse::<u8>() {
            Ok(v) if v <= 191 => (Some(v), r),
            _ => (None, line),
        },
        _ => (None, line),
    };
    let severity = pri.map(|p| p & 7);

    // RFC 5424.
    if let Some(r) = rest.strip_prefix("1 ") {
        let (_time, r) = token(r);
        let (host, r) = token(r);
        let (app, r) = token(r);
        let (_procid, r) = token(r);
        let (_msgid, mut r) = token(r);
        // Structured data: "-" or one or more [..] groups (\] escapes inside).
        if let Some(x) = r.strip_prefix('-') {
            r = x;
        } else {
            while r.starts_with('[') {
                let mut esc = false;
                let mut end = r.len();
                for (i, c) in r.char_indices().skip(1) {
                    match c {
                        '\\' if !esc => esc = true,
                        ']' if !esc => {
                            end = i + 1;
                            break;
                        }
                        _ => esc = false,
                    }
                }
                r = &r[end..];
            }
        }
        let text = r.strip_prefix(' ').unwrap_or(r).trim_start_matches('\u{feff}');
        return Message {
            severity,
            host: nil(host),
            app: nil(app),
            text: text.to_string(),
        };
    }

    // RFC 3164: optional "Mmm dd hh:mm:ss ", then host, then "tag[pid]: ".
    let mut r = rest;
    let mut host = None;
    // `get`: the first bytes may be part of a multibyte character (fuzzing found a panic).
    if r.len() >= 16 && r.get(..3).is_some_and(|m| MONTHS.contains(&m)) && r.as_bytes()[15] == b' ' {
        r = &r[16..];
        let (h, after) = token(r);
        if !h.is_empty() && !h.ends_with(':') {
            host = Some(h.to_string());
            r = after;
        }
    }
    let mut app = None;
    if let Some(colon) = r.find(": ") {
        let tag = &r[..colon];
        if !tag.is_empty() && tag.len() <= 48 && !tag.contains(' ') {
            let name = tag.split('[').next().unwrap_or(tag);
            app = nil(name);
            r = &r[colon + 2..];
        }
    }
    Message {
        severity,
        host,
        app,
        text: r.trim().to_string(),
    }
}

pub fn to_notification(m: &Message, peer: &str, received_at: i64) -> NewNotification {
    let first = m.text.lines().next().unwrap_or("").trim();
    let short: String = first.chars().take(160).collect();
    let title = match &m.app {
        Some(a) => format!("{a}: {short}"),
        None if short.is_empty() => "(empty syslog message)".into(),
        None => short,
    };
    let host = m.host.clone().unwrap_or_else(|| peer.to_string());
    let mut tags = vec!["syslog".to_string()];
    if let Some(a) = &m.app {
        tags.push(a.clone());
    }
    NewNotification {
        source: Source::Syslog,
        origin: format!("{host} ({peer})"),
        severity: m.severity.map(Severity::from_syslog).unwrap_or(Severity::Notice),
        title,
        body: m.text.clone(),
        tags,
        raw: None,
        dedupe_key: Some(format!(
            "syslog:{host}:{}",
            m.text.chars().take(200).collect::<String>()
        )),
        received_at,
    }
    .clamp()
}

/// Per-minute budget.
struct Rate {
    minute: i64,
    used: u32,
}

impl Rate {
    fn allow(&mut self, now: i64) -> bool {
        let m = now / 60;
        if m != self.minute {
            self.minute = m;
            self.used = 0;
        }
        self.used += 1;
        self.used <= RATE_PER_MINUTE
    }
}

#[derive(Clone, Default)]
pub struct SyslogHandle {
    status: Arc<Mutex<SyslogStatus>>,
    nudge: Arc<Notify>,
    guard: Arc<Guard>,
}

impl SyslogHandle {
    pub fn status(&self) -> SyslogStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn nudge(&self) {
        self.nudge.notify_one();
    }
}

/// As [`update`], for counters a flood can drive (refused, filtered, rate limited): the
/// status changes every time, the event goes out at most once a second.
fn count(app: &App, h: &SyslogHandle, f: impl FnOnce(&mut SyslogStatus)) {
    let st = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut st);
        st.clone()
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    if h.guard.status_due("Syslog", now_ms) {
        let _ = app.event_sender().send(Event::Syslog(st));
    }
}

fn update(app: &App, h: &SyslogHandle, f: impl FnOnce(&mut SyslogStatus)) {
    let changed = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        (*st != before).then(|| st.clone())
    };
    if let Some(st) = changed {
        let _ = app.event_sender().send(Event::Syslog(st));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Listen {
    addr: SocketAddr,
    access: Access,
    min: Severity,
    tls: bool,
    allow_legacy: bool,
}

impl Want {
    /// Same sockets and filters: only the allow list may differ (applied in place).
    fn same_socket(&self, other: &Want) -> bool {
        match (self, other) {
            (Want::Listen(a), Want::Listen(b)) => {
                (a.addr, a.min, a.tls, a.allow_legacy) == (b.addr, b.min, b.tls, b.allow_legacy)
            }
            (a, b) => a == b,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    Off,
    NotManaged,
    Listen(Listen),
}

fn want(cfg: &AppConfig) -> Want {
    if !cfg.syslog.enabled {
        return Want::Off;
    }
    match cfg.syslog_port() {
        Some(port) => Want::Listen(Listen {
            addr: SocketAddr::from((cfg.network.host_address, port)),
            access: Access::from_config(cfg),
            min: cfg.syslog.min_severity,
            tls: cfg.syslog.tls,
            allow_legacy: cfg.tls.allow_legacy,
        }),
        None => Want::NotManaged,
    }
}

/// Shared by the UDP and TCP sides of one listener.
struct Sink {
    app: Arc<App>,
    h: SyslogHandle,
    min: Severity,
    rate: Mutex<Rate>,
    /// Updated in place by the supervisor: allow-list changes need no new sockets.
    access: Mutex<Access>,
}

impl Sink {
    /// Whether `peer` may send; refusals are counted and reported (throttled).
    fn admit(&self, peer: IpAddr) -> bool {
        let policy = self.access.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let v = self.h.guard.check(&policy, peer);
        if v == Verdict::Allowed {
            return true;
        }
        count(&self.app, &self.h, |s| {
            s.refused += 1;
            s.last_refused = Some(format!("{peer}: {}", v.describe()));
        });
        let (app, h) = (self.app.clone(), self.h.clone());
        tokio::spawn(async move { h.guard.report(&app, "Syslog", peer, &v).await });
        false
    }

    /// One message from a TCP connection: the allow list is checked again (it may have
    /// changed since the connection was accepted).
    async fn tcp_line(&self, line: &[u8], peer: IpAddr) -> bool {
        if !self.admit(peer) {
            return false;
        }
        self.line(line, peer).await;
        true
    }

    async fn line(&self, line: &[u8], peer: IpAddr) {
        let text = String::from_utf8_lossy(line);
        if text.trim().is_empty() {
            return;
        }
        // Parsing never takes the receiver down (F3).
        let Ok(m) = std::panic::catch_unwind(|| parse(&text)) else {
            warn!("syslog: a message from {peer} could not be parsed (dropped)");
            return;
        };
        let sev = m.severity.map(Severity::from_syslog).unwrap_or(Severity::Notice);
        if sev < self.min {
            count(&self.app, &self.h, |s| s.filtered += 1);
            return;
        }
        let t = now();
        let allowed = self.rate.lock().unwrap_or_else(|p| p.into_inner()).allow(t);
        if !allowed {
            count(&self.app, &self.h, |s| s.rate_limited += 1);
            return;
        }
        match self.app.ingest(to_notification(&m, &peer.to_string(), t)).await {
            Ok(_) => update(&self.app, &self.h, |s| {
                s.received += 1;
                s.last_received = Some(t);
            }),
            Err(e) => warn!("syslog: storing a message from {peer} failed: {e}"),
        }
    }
}

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> SyslogHandle {
    let h = SyslogHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut current: Option<(Want, Vec<JoinHandle<()>>)> = None;
        let mut bound_fp: Option<String> = None;
        let mut sink_now: Option<Arc<Sink>> = None;
        loop {
            let cfg = app.config().await;
            let w = want(&cfg);
            if let (Want::Listen(l), Some(sink)) = (&w, &sink_now) {
                *sink.access.lock().unwrap_or_else(|p| p.into_inner()) = l.access.clone();
            }
            let stale_cert = bound_fp
                .as_deref()
                .is_some_and(|fp| crate::smtp::certificate_outdated(&app, fp, cfg.network.host_address));
            // A finished task is rebound (docs/security-review.zh-TW.md F3).
            if stale_cert
                || !matches!(&current, Some((cw, tasks)) if cw.same_socket(&w) && !tasks.iter().any(|t| t.is_finished()))
            {
                sink_now = None;
                if let Some((_, tasks)) = current.take() {
                    // Wait until the old sockets are really closed (else: 10048 on rebind).
                    tasks.iter().for_each(JoinHandle::abort);
                    for t in tasks {
                        let _ = t.await;
                    }
                }
                bound_fp = None;
                let quiet = |state| {
                    update(&app, &h, |s| {
                        s.state = state;
                        s.listen = None;
                        s.tls = false;
                    })
                };
                match &w {
                    Want::Off => {
                        quiet(SmtpState::Off);
                        current = Some((w, vec![]));
                    }
                    Want::NotManaged => {
                        quiet(SmtpState::NotManaged);
                        current = Some((w, vec![]));
                    }
                    Want::Listen(l) => match bind(&app, l).await {
                        Ok((udp, tcp, tls)) => {
                            info!(
                                "syslog: listening on {} ({})",
                                l.addr,
                                if tls.is_some() { "TLS over TCP" } else { "UDP and TCP" }
                            );
                            bound_fp = tls.as_ref().map(|a| a.fingerprint.clone());
                            let sink = Arc::new(Sink {
                                app: app.clone(),
                                h: h.clone(),
                                min: l.min,
                                rate: Mutex::new(Rate { minute: 0, used: 0 }),
                                access: Mutex::new(l.access.clone()),
                            });
                            let sink_ref = sink.clone();
                            let mut tasks = vec![tokio::spawn(tcp_loop(tcp, sink.clone(), tls))];
                            if let Some(udp) = udp {
                                tasks.push(tokio::spawn(udp_loop(udp, sink)));
                            }
                            let (addr, with_tls) = (l.addr.to_string(), l.tls);
                            update(&app, &h, |s| {
                                s.state = SmtpState::Listening;
                                s.listen = Some(addr);
                                s.tls = with_tls;
                            });
                            sink_now = Some(sink_ref);
                            current = Some((w, tasks));
                        }
                        Err(e) => {
                            let msg = format!("{}: {e}", l.addr);
                            if !matches!(&h.status().state, SmtpState::Waiting(m) if *m == msg) {
                                warn!("syslog: cannot listen on {msg}");
                            }
                            let addr = l.addr.to_string();
                            update(&app, &h, |s| {
                                s.state = SmtpState::Waiting(msg.clone());
                                s.listen = Some(addr);
                            });
                        }
                    },
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(RECHECK) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
        if let Some((_, tasks)) = current {
            tasks.iter().for_each(JoinHandle::abort);
        }
    });
    handle
}

type Bound = (Option<UdpSocket>, TcpListener, Option<crate::tlsaccept::Acceptors>);

/// Sockets for a listener: UDP + TCP, or TCP with TLS.
async fn bind(app: &App, l: &Listen) -> Result<Bound, String> {
    if l.tls {
        let host = match l.addr.ip() {
            IpAddr::V4(v) => v,
            IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
        };
        let tls = crate::smtp::receiver_tls(app, host, l.allow_legacy)
            .await
            .map_err(|e| format!("TLS: {e}"))?;
        let tcp = TcpListener::bind(l.addr).await.map_err(|e| e.to_string())?;
        return Ok((None, tcp, Some(tls)));
    }
    let udp = UdpSocket::bind(l.addr).await.map_err(|e| e.to_string())?;
    let tcp = TcpListener::bind(l.addr).await.map_err(|e| e.to_string())?;
    Ok((Some(udp), tcp, None))
}

async fn udp_loop(sock: UdpSocket, sink: Arc<Sink>) {
    let mut buf = vec![0u8; MAX_FRAME];
    loop {
        let (n, peer) = match sock.recv_from(&mut buf).await {
            Ok(x) => x,
            // Windows reports ICMP "port unreachable" of earlier sends as errors here.
            Err(_) => continue,
        };
        if sink.admit(peer.ip()) {
            // One message per datagram (some senders put several lines in one).
            for line in buf[..n].split(|b| *b == b'\n') {
                sink.line(line, peer.ip()).await;
            }
        }
    }
}

async fn tcp_loop(l: TcpListener, sink: Arc<Sink>, tls: Option<crate::tlsaccept::Acceptors>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok((stream, peer)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        };
        if !sink.admit(peer.ip()) || !sink.h.guard.admit_connection(peer.ip()) {
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let (sink, tls) = (sink.clone(), tls.clone());
        tokio::spawn(async move {
            match tls {
                Some(t) => match crate::tlsaccept::accept(&t, stream).await {
                    Ok((s, _)) => {
                        let _ = tcp_conn(s, peer.ip(), &sink).await;
                    }
                    Err(e) => info!("syslog: {peer}: {e}"),
                },
                None => {
                    let _ = tcp_conn(stream, peer.ip(), &sink).await;
                }
            }
            drop(permit);
        });
    }
}

/// Reads frames: "<len> <msg>" (octet counting) or one message per line.
async fn tcp_conn<S: AsyncRead + Unpin>(stream: S, peer: IpAddr, sink: &Sink) -> std::io::Result<()> {
    let mut r = BufReader::new(stream);
    loop {
        let first = match tokio::time::timeout(IDLE_TIMEOUT, r.fill_buf()).await {
            Ok(Ok([])) => return Ok(()),
            Ok(Ok(b)) => b[0],
            Ok(Err(e)) => return Err(e),
            Err(_) => return Ok(()),
        };
        // Once a frame has started it must arrive within FRAME_TIMEOUT: a sender trickling
        // bytes cannot hold a connection slot forever (docs/security-review.zh-TW.md F7).
        let late = || std::io::Error::new(std::io::ErrorKind::TimedOut, "frame too slow");
        if first.is_ascii_digit() {
            let frame = async {
                let mut len = Vec::new();
                (&mut r).take(8).read_until(b' ', &mut len).await?;
                let n: usize = std::str::from_utf8(&len)
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                    .filter(|n| *n <= MAX_FRAME)
                    .ok_or_else(|| std::io::Error::other("bad frame length"))?;
                let mut msg = vec![0u8; n];
                r.read_exact(&mut msg).await?;
                Ok::<_, std::io::Error>(msg)
            };
            let msg = tokio::time::timeout(FRAME_TIMEOUT, frame).await.map_err(|_| late())??;
            if !sink.tcp_line(&msg, peer).await {
                return Ok(());
            }
        } else {
            let mut line = Vec::new();
            tokio::time::timeout(
                FRAME_TIMEOUT,
                (&mut r).take(MAX_FRAME as u64).read_until(b'\n', &mut line),
            )
            .await
            .map_err(|_| late())??;
            if !sink.tcp_line(&line, peer).await {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpStream;

    /// Inputs that once crashed the receiver (fuzzing, docs/security-review.zh-TW.md).
    #[test]
    fn adversarial_inputs_do_not_panic() {
        for s in [
            "<13>éé0123456789012 x",
            "<13>é",
            "<1>1 ",
            "<1>1 [",
            r"<1>1 [\",
            "<>",
            "<191>",
        ] {
            let _ = parse(s);
        }
    }

    #[test]
    fn rfc3164_qnap_style() {
        let m = parse(
            "<12>Nov 22 00:40:01 NAS421 qlogd[1234]: event log: Users: admin, Action: Disk 3 temperature is too high\n",
        );
        assert_eq!(m.severity, Some(4));
        assert_eq!(m.host.as_deref(), Some("NAS421"));
        assert_eq!(m.app.as_deref(), Some("qlogd"));
        assert!(m.text.starts_with("event log: Users: admin"));
        let n = to_notification(&m, "192.168.137.92", 1);
        assert_eq!(n.severity, Severity::Warning);
        assert!(n.title.starts_with("qlogd: event log"));
        assert_eq!(n.origin, "NAS421 (192.168.137.92)");
    }

    #[test]
    fn rfc5424_and_bare_lines() {
        let m = parse(r#"<165>1 2026-11-22T00:40:01Z nas app 42 ID47 [ex@1 a="x\]y"][b@2] hello world"#);
        assert_eq!(m.severity, Some(5));
        assert_eq!(m.host.as_deref(), Some("nas"));
        assert_eq!(m.app.as_deref(), Some("app"));
        assert_eq!(m.text, "hello world");
        let m = parse("<11>1 - - - - - - \u{feff}x");
        assert_eq!((m.host, m.app, m.text.as_str()), (None, None, "x"));
        let m = parse("just text");
        assert_eq!((m.severity, m.text.as_str()), (None, "just text"));
        let m = parse("<999>x");
        assert_eq!(m.severity, None);
        assert_eq!(
            to_notification(&parse("<14>kernel: up"), "p", 0).severity,
            Severity::Info
        );
    }

    #[test]
    fn rate() {
        let mut r = Rate { minute: 0, used: 0 };
        assert!((0..RATE_PER_MINUTE).all(|_| r.allow(60)));
        assert!(!r.allow(61));
        assert!(r.allow(120), "next minute");
    }

    #[tokio::test]
    async fn udp_and_tcp_into_the_store() {
        use nlm_ipc::{Request, Response};
        let dir = std::env::temp_dir().join(format!("nlm-syslog-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let h = SyslogHandle::default();
        let sink = Arc::new(Sink {
            app: app.clone(),
            h: h.clone(),
            min: Severity::Warning,
            rate: Mutex::new(Rate { minute: 0, used: 0 }),
            access: Mutex::new({
                let mut c = AppConfig::default();
                c.senders.allow_local = true;
                Access::from_config(&c)
            }),
        });
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (ua, ta) = (udp.local_addr().unwrap(), tcp.local_addr().unwrap());
        let t1 = tokio::spawn(udp_loop(udp, sink.clone()));
        let t2 = tokio::spawn(tcp_loop(tcp, sink, None));

        let c = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        // Adversarial: the datagram that once killed the receiver (F3), a frame of garbage
        // and an oversized octet count on TCP; the valid messages after them still arrive.
        c.send_to("<13>éé0123456789012 x".as_bytes(), ua).await.unwrap();
        c.send_to(&[0xff, 0xfe, 0x00, b'<', 0xc3], ua).await.unwrap();
        let mut bad = TcpStream::connect(ta).await.unwrap();
        bad.write_all(b"99999999 x").await.unwrap();
        c.send_to(b"<11>Nov 22 00:40:01 nas raid: volume degraded", ua)
            .await
            .unwrap();
        c.send_to(b"<14>Nov 22 00:40:02 nas smbd: login ok", ua).await.unwrap();
        let mut s = TcpStream::connect(ta).await.unwrap();
        s.write_all(b"26 <12>backup: job failed now<10>lines: one\n")
            .await
            .unwrap();
        s.shutdown().await.unwrap();

        for _ in 0..50 {
            if h.status().received == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let st = h.status();
        assert_eq!((st.received, st.filtered), (3, 3), "{st:?}");
        let Response::Notifications(list) = app.handle(Request::List(Default::default()), false).await else {
            panic!()
        };
        let titles: Vec<&str> = list.iter().map(|n| n.title.as_str()).collect();
        assert!(titles.contains(&"raid: volume degraded"), "{titles:?}");
        assert!(titles.contains(&"backup: job failed now"), "{titles:?}");
        assert!(titles.contains(&"lines: one"), "{titles:?}");
        t1.abort();
        t2.abort();

        // Not an allowed sender: counted, reported, not stored.
        let h2 = SyslogHandle::default();
        let strict = Arc::new(Sink {
            app: app.clone(),
            h: h2.clone(),
            min: Severity::Debug,
            rate: Mutex::new(Rate { minute: 0, used: 0 }),
            access: Mutex::new(Access::from_config(&AppConfig::default())),
        });
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let ua = udp.local_addr().unwrap();
        let t3 = tokio::spawn(udp_loop(udp, strict.clone()));
        c.send_to(b"<11>evil: spoofed", ua).await.unwrap();
        for _ in 0..50 {
            if h2.status().refused == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!((h2.status().refused, h2.status().received), (1, 0));
        t3.abort();

        // TLS over TCP.
        let acc = crate::smtp::receiver_tls(&app, Ipv4Addr::LOCALHOST, true)
            .await
            .unwrap();
        let cert = app.secret(crate::tls::SECRET_CERT).unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ta = tcp.local_addr().unwrap();
        let sink = Arc::new(Sink {
            app: app.clone(),
            h: h.clone(),
            min: Severity::Warning,
            rate: Mutex::new(Rate { minute: 0, used: 0 }),
            access: Mutex::new({
                let mut c = AppConfig::default();
                c.senders.allow_local = true;
                Access::from_config(&c)
            }),
        });
        let t4 = tokio::spawn(tcp_loop(tcp, sink, Some(acc)));
        let mut roots = rustls::RootCertStore::empty();
        roots.add(rustls::pki_types::CertificateDer::from(cert)).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut s = tokio_rustls::TlsConnector::from(Arc::new(client))
            .connect(
                rustls::pki_types::ServerName::IpAddress(Ipv4Addr::LOCALHOST.into()),
                TcpStream::connect(ta).await.unwrap(),
            )
            .await
            .unwrap();
        s.write_all(b"21 <11>tls: over tls now").await.unwrap();
        s.shutdown().await.unwrap();
        for _ in 0..50 {
            if h.status().received == 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(h.status().received, 4);
        t4.abort();
        drop(app);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }
}
