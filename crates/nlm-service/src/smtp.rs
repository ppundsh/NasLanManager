//! The e-mail receiver (M3): listens on the direct link's host address while the link is
//! managed and the receiver is switched on; every message becomes a notification.
//!
//! A supervisor task follows the configuration (re-checked every few seconds and right after
//! it changes) and (re)binds the listener; each connection runs an [`nlm_smtp::Session`].
//! Security: plain, STARTTLS or implicit TLS with a self-signed certificate ([`crate::tls`]);
//! optional login with the user name from the configuration and the stored password.

use crate::access::{Guard, Policy as Access, Verdict};
use crate::app::App;
use crate::now;
use crate::tlsaccept::{Acceptors, Stream};
use log::{info, warn};
use nlm_core::config::{AppConfig, SmtpSecurity};
use nlm_core::smtp::{SmtpState, SmtpStatus};
use nlm_ipc::Event;
use nlm_smtp::{Limits, Policy, Session};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinHandle;

/// Secret holding the login password.
pub const SECRET_PASSWORD: &str = "smtp.password";
/// Messages per minute and listener; more get "451 try again later".
const MESSAGES_PER_MINUTE: u32 = 30;

/// Concurrent connections (a NAS sends one mail at a time).
const MAX_CONNECTIONS: usize = 8;
/// Longest line accepted (commands and body lines; RFC 5321 allows 1000).
const MAX_LINE: u64 = 64 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const DATA_TIMEOUT: Duration = Duration::from_secs(300);
const RECHECK: Duration = Duration::from_secs(5);

/// Shared with the app: status for requests, a nudge after configuration changes.
#[derive(Clone, Default)]
pub struct SmtpHandle {
    status: Arc<Mutex<SmtpStatus>>,
    nudge: Arc<Notify>,
    guard: Arc<Guard>,
    /// (minute, messages) for the rate limit.
    rate: Arc<Mutex<(i64, u32)>>,
    /// The allow list in force; updated in place, so a change applies to the next connection
    /// without rebinding the socket.
    access: Arc<Mutex<Access>>,
}

impl SmtpHandle {
    pub fn status(&self) -> SmtpStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Re-read the configuration now.
    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    fn allow_message(&self, now: i64) -> bool {
        let mut r = self.rate.lock().unwrap_or_else(|p| p.into_inner());
        if r.0 != now / 60 {
            *r = (now / 60, 0);
        }
        r.1 += 1;
        r.1 <= MESSAGES_PER_MINUTE
    }
}

/// How to listen.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listen {
    addr: SocketAddr,
    security: SmtpSecurity,
    credentials: Option<(String, String)>,
    access: Access,
    allow_legacy: bool,
}

impl Listen {
    /// The parts that need a new socket when they change (not the allow list).
    fn socket(&self) -> (SocketAddr, SmtpSecurity, Option<(String, String)>, bool) {
        (self.addr, self.security, self.credentials.clone(), self.allow_legacy)
    }
}

impl Want {
    fn same_socket(&self, other: &Want) -> bool {
        match (self, other) {
            (Want::Listen(a), Want::Listen(b)) => a.socket() == b.socket(),
            (a, b) => a == b,
        }
    }
}

/// What the configuration asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    Off,
    NotManaged,
    NeedsPassword,
    Listen(Listen),
}

fn want(cfg: &AppConfig, password: Option<String>) -> Want {
    if !cfg.smtp.enabled {
        return Want::Off;
    }
    let Some(port) = cfg.smtp_port() else {
        return Want::NotManaged;
    };
    let credentials = if cfg.smtp.require_auth {
        match password {
            Some(p) if !p.is_empty() => Some((cfg.smtp.username.clone(), p)),
            _ => return Want::NeedsPassword,
        }
    } else {
        None
    };
    Want::Listen(Listen {
        addr: SocketAddr::from((cfg.network.host_address, port)),
        security: cfg.smtp.security,
        credentials,
        access: Access::from_config(cfg),
        allow_legacy: cfg.tls.allow_legacy,
    })
}

/// The app's encrypted store as certificate storage.
struct AppSecrets<'a>(&'a App);

impl crate::tls::Secrets for AppSecrets<'_> {
    fn get(&self, name: &str) -> Option<Vec<u8>> {
        self.0.secret(name)
    }
    fn put(&self, name: &str, value: &[u8]) -> Result<(), String> {
        self.0.set_secret(name, Some(value))
    }
}

/// The receivers' certificate as stored (for status and the renewal check).
pub fn certificate_info(app: &App) -> Option<nlm_core::smtp::CertInfo> {
    crate::tls::info(&AppSecrets(app))
}

/// Replaces the receivers' certificate now (the receivers pick it up on their next check).
pub async fn renew_certificate(app: &App) -> Result<nlm_core::smtp::CertInfo, String> {
    let host = app.config().await.network.host_address;
    let info = crate::tls::renew(&AppSecrets(app), host, &host_name(), now())?;
    info!("tls: certificate renewed on request, SHA-256 {}", info.fingerprint);
    report_new_certificate(app, "requested", &info).await;
    Ok(info)
}

/// The bound certificate is no longer the current one (renewed elsewhere, or due).
pub fn certificate_outdated(app: &App, bound_fp: &str, host: Ipv4Addr) -> bool {
    let secrets = AppSecrets(app);
    crate::tls::needs_new(&secrets, host, now()).is_some()
        || crate::tls::info(&secrets).is_none_or(|i| i.fingerprint != bound_fp)
}

/// TLS acceptors for a listener (None for plain SMTP); reports a certificate that was just
/// renewed.
async fn tls_for(app: &App, l: &Listen) -> Result<Option<Acceptors>, String> {
    if l.security == SmtpSecurity::None {
        return Ok(None);
    }
    let host = match l.addr.ip() {
        IpAddr::V4(v) => v,
        IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
    };
    receiver_tls(app, host, l.allow_legacy).await.map(Some)
}

/// The receivers' certificate as TLS acceptors (shared with syslog over TLS).
pub async fn receiver_tls(app: &App, host: Ipv4Addr, allow_legacy: bool) -> Result<Acceptors, String> {
    let (cert, key, made) = crate::tls::certificate(&AppSecrets(app), host, &host_name(), now())?;
    if let (Some(why), Some(info)) = (made, crate::tls::info(&AppSecrets(app))) {
        info!("tls: new receiver certificate ({why}), SHA-256 {}", info.fingerprint);
        // The first one is expected; replacements are worth telling.
        if why != "none yet" {
            report_new_certificate(app, why, &info).await;
        }
    }
    Acceptors::new(&cert, &key, allow_legacy)
}

/// Tells the user a certificate was replaced (a NAS that pinned the old one must accept it).
pub async fn report_new_certificate(app: &App, why: &str, info: &nlm_core::smtp::CertInfo) {
    let reason = match why {
        "expires soon" => "舊憑證即將到期",
        "host address changed" => "直連網路的本機 IP 已變更",
        "key type changed" => "改用 RSA 憑證（舊版 NAS 相容）",
        "requested" => "依要求重新產生",
        _ => "舊憑證不完整",
    };
    let n = nlm_core::notification::NewNotification {
        source: nlm_core::notification::Source::System,
        origin: "NasLanManager (TLS)".into(),
        severity: nlm_core::notification::Severity::Notice,
        title: "接收器的 TLS 憑證已更新".into(),
        body: format!(
            "原因：{reason}\n新的 SHA-256 指紋：{}\n有效 {} 天。\n若 NAS 有記住舊憑證，請在 NAS 上重新接受。",
            info.fingerprint,
            info.days_left(now())
        ),
        tags: vec!["security".into(), "tls".into()],
        raw: None,
        dedupe_key: Some(format!("tls-renewed:{}", info.fingerprint)),
        received_at: now(),
    };
    if let Err(e) = app.ingest(n.clamp()).await {
        warn!("tls: reporting the new certificate failed: {e}");
    }
}

/// Sets the status (keeping the counters) and announces it when it changed.
fn update(app: &App, h: &SmtpHandle, f: impl FnOnce(&mut SmtpStatus)) {
    let changed = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        (*st != before).then(|| st.clone())
    };
    if let Some(st) = changed {
        let _ = app.event_sender().send(Event::Smtp(st));
    }
}

/// Starts the supervisor; it ends when `stop` turns true.
pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> SmtpHandle {
    let h = SmtpHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut current: Option<(Want, Option<JoinHandle<()>>)> = None;
        let mut bound_fp: Option<String> = None;
        loop {
            let cfg = app.config().await;
            let password = app
                .secret(SECRET_PASSWORD)
                .map(|p| String::from_utf8_lossy(&p).into_owned());
            let password_set = password.as_deref().is_some_and(|p| !p.is_empty());
            let cert = certificate_info(&app);
            update(&app, &h, |s| {
                s.password_set = password_set;
                s.certificate = cert;
            });
            let w = want(&cfg, password);
            // A renewed (or due) certificate means binding again with the new one.
            let stale_cert = bound_fp
                .as_deref()
                .is_some_and(|fp| certificate_outdated(&app, fp, cfg.network.host_address));
            if let Want::Listen(l) = &w {
                *h.access.lock().unwrap_or_else(|p| p.into_inner()) = l.access.clone();
            }
            // A finished task (a panic, or anything else that ended it) is rebound, so one bad
            // message cannot leave the receiver down (docs/security-review.zh-TW.md F3).
            let up_to_date = !stale_cert
                && matches!(&current, Some((cw, t)) if cw.same_socket(&w) && !t.as_ref().is_some_and(|t| t.is_finished()));
            if !up_to_date {
                if let Some((_, Some(task))) = current.take() {
                    // Wait until the old socket is really closed (else: 10048 on rebind).
                    task.abort();
                    let _ = task.await;
                }
                bound_fp = None;
                let quiet = |state: SmtpState| {
                    update(&app, &h, |s| {
                        s.state = state;
                        s.listen = None;
                    })
                };
                match &w {
                    Want::Off => {
                        quiet(SmtpState::Off);
                        current = Some((w, None));
                    }
                    Want::NotManaged => {
                        quiet(SmtpState::NotManaged);
                        current = Some((w, None));
                    }
                    Want::NeedsPassword => {
                        quiet(SmtpState::NeedsPassword);
                        current = Some((w, None));
                    }
                    Want::Listen(l) => {
                        let bound = match tls_for(&app, l).await {
                            Ok(tls) => TcpListener::bind(l.addr)
                                .await
                                .map(|s| (s, tls))
                                .map_err(|e| e.to_string()),
                            Err(e) => Err(format!("TLS: {e}")),
                        };
                        match bound {
                            Ok((sock, tls)) => {
                                info!("smtp: listening on {} ({:?})", l.addr, l.security);
                                bound_fp = tls.as_ref().map(|a| a.fingerprint.clone());
                                let cert = certificate_info(&app);
                                let task = tokio::spawn(accept_loop(app.clone(), h.clone(), sock, l.clone(), tls));
                                update(&app, &h, |s| {
                                    s.state = SmtpState::Listening;
                                    s.listen = Some(l.addr.to_string());
                                    s.certificate = cert;
                                });
                                current = Some((w, Some(task)));
                            }
                            Err(e) => {
                                // Usually the address is not on the adapter yet (10049); retried.
                                let msg = format!("{}: {e}", l.addr);
                                let first = !matches!(&h.status().state, SmtpState::Waiting(m) if *m == msg);
                                if first {
                                    warn!("smtp: cannot listen on {msg}");
                                }
                                let addr = l.addr.to_string();
                                update(&app, &h, |s| {
                                    s.state = SmtpState::Waiting(msg.clone());
                                    s.listen = Some(addr);
                                });
                            }
                        }
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(RECHECK) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
        if let Some((_, Some(task))) = current {
            task.abort();
        }
    });
    handle
}

async fn accept_loop(app: Arc<App>, h: SmtpHandle, l: TcpListener, cfg: Listen, tls: Option<Acceptors>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    *h.access.lock().unwrap_or_else(|p| p.into_inner()) = cfg.access.clone();
    let cfg = Arc::new(cfg);
    loop {
        let (stream, peer) = match l.accept().await {
            Ok(x) => x,
            Err(e) => {
                warn!("smtp: accept: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        let policy = h.access.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let verdict = h.guard.check(&policy, peer.ip());
        if verdict != Verdict::Allowed {
            update(&app, &h, |st| {
                st.refused += 1;
                st.last_refused = Some(format!("{}: {}", peer.ip(), verdict.describe()));
            });
            if cfg.security != SmtpSecurity::Tls {
                let mut s = stream;
                let _ = s.write_all(b"554 5.7.1 Access denied\r\n").await;
            }
            let (app, h) = (app.clone(), h.clone());
            tokio::spawn(async move { h.guard.report(&app, "SMTP", peer.ip(), &verdict).await });
            continue;
        }
        if !h.guard.admit_connection(peer.ip()) {
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            if cfg.security != SmtpSecurity::Tls {
                let mut s = stream;
                let _ = s.write_all(b"421 4.3.2 Too many connections, try later\r\n").await;
            }
            continue;
        };
        let (app, h, cfg, tls) = (app.clone(), h.clone(), cfg.clone(), tls.clone());
        tokio::spawn(async move {
            if let Err(e) = connection(&app, &h, stream, peer, &cfg, tls).await {
                info!("smtp: {peer}: {e}");
                update(&app, &h, |st| st.last_error = Some(format!("{peer}: {e}")));
            }
            drop(permit);
        });
    }
}

fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "naslanmanager".into())
}

/// Handshake, remembering how it was made for the status.
async fn handshake(app: &App, h: &SmtpHandle, tls: &Acceptors, tcp: TcpStream) -> std::io::Result<Stream> {
    let (s, how) = crate::tlsaccept::accept(tls, tcp).await?;
    update(app, h, |st| st.last_tls = Some(how));
    Ok(s)
}

/// One SMTP conversation.
async fn connection(
    app: &App,
    h: &SmtpHandle,
    stream: TcpStream,
    peer: SocketAddr,
    cfg: &Listen,
    tls: Option<Acceptors>,
) -> std::io::Result<()> {
    let implicit = cfg.security == SmtpSecurity::Tls;
    let conn = match (&tls, implicit) {
        (Some(t), true) => handshake(app, h, t, stream).await?,
        _ => Stream::Plain(stream),
    };
    let mut io = BufReader::new(conn);
    let policy = Policy {
        credentials: cfg.credentials.clone(),
        starttls: cfg.security == SmtpSecurity::StartTls && tls.is_some(),
        require_tls: cfg.security == SmtpSecurity::StartTls,
        tls_active: implicit,
    };
    let mut s = Session::new(&host_name(), Limits::default(), policy);
    io.get_mut().write_all(s.greeting().as_bytes()).await?;
    let mut line = Vec::with_capacity(256);
    loop {
        line.clear();
        let limit = if s.in_data() { DATA_TIMEOUT } else { COMMAND_TIMEOUT };
        // A TLS ClientHello (0x16 0x03) on a plain port: the NAS is set to SSL/TLS but this
        // receiver is not. Say so instead of waiting for a line that never comes.
        if !io.get_ref().is_tls() && !s.in_data() {
            if let Ok(Ok(buf)) = tokio::time::timeout(limit, io.fill_buf()).await {
                if buf.starts_with(&[0x16, 0x03]) {
                    let msg = format!(
                        "{}: TLS on a plain port (set the NAS to no encryption, or choose SSL/TLS here)",
                        peer.ip()
                    );
                    warn!("smtp: {msg}");
                    update(app, h, |st| st.last_error = Some(msg));
                    return Ok(());
                }
            }
        }
        let n = match tokio::time::timeout(limit, (&mut io).take(MAX_LINE).read_until(b'\n', &mut line)).await {
            Ok(r) => r?,
            Err(_) => {
                let _ = io.get_mut().write_all(b"421 4.4.2 Timeout, closing\r\n").await;
                return Ok(());
            }
        };
        if n == 0 {
            return Ok(()); // closed by the client
        }
        if !line.ends_with(b"\n") {
            let _ = io.get_mut().write_all(b"500 5.5.6 Line too long\r\n").await;
            return Ok(());
        }
        line.pop(); // the LF
        let crlf = line.last() == Some(&b'\r');
        if crlf {
            line.pop();
        }
        let mut out = s.line(&line, crlf);
        if out.auth_failed && h.guard.login_failed(peer.ip()) {
            let v = Verdict::LockedOut;
            update(app, h, |st| {
                st.refused += 1;
                st.last_refused = Some(format!("{}: {}", peer.ip(), v.describe()));
            });
            h.guard.report(app, "SMTP", peer.ip(), &v).await;
            let _ = io
                .get_mut()
                .write_all(b"421 4.7.0 Too many failed logins, try later\r\n")
                .await;
            return Ok(());
        }
        // The allow list may have changed since this connection was accepted (clients keep
        // connections open and reuse them): check again for every message.
        if out.message.is_some() {
            let policy = h.access.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let v = h.guard.check(&policy, peer.ip());
            if v != Verdict::Allowed {
                update(app, h, |st| {
                    st.refused += 1;
                    st.last_refused = Some(format!("{}: {}", peer.ip(), v.describe()));
                });
                h.guard.report(app, "SMTP", peer.ip(), &v).await;
                let _ = io.get_mut().write_all(b"554 5.7.1 Access denied\r\n").await;
                return Ok(());
            }
        }
        if out.message.is_some() && !h.allow_message(now()) {
            out.message = None;
            out.reply = Some("451 4.7.1 Too many messages, try again later\r\n".into());
        }
        if let Some(env) = out.message.take() {
            let n = nlm_smtp::to_notification(&env, &peer.ip().to_string(), now());
            let title = n.title.clone();
            match app.ingest(n).await {
                Ok(_) => {
                    info!("smtp: message from {:?} ({}): {title:?}", env.mail_from, peer.ip());
                    update(app, h, |st| {
                        st.received += 1;
                        st.last_received = Some(now());
                        // Whatever went wrong before is solved now.
                        st.last_error = None;
                    });
                }
                Err(e) => {
                    warn!("smtp: storing a message from {} failed: {e}", peer.ip());
                    update(app, h, |st| st.last_error = Some(e.to_string()));
                    out.reply = Some("451 4.3.0 Could not store the message, try again later\r\n".into());
                }
            }
        }
        if let Some(reply) = &out.reply {
            io.get_mut().write_all(reply.as_bytes()).await?;
        }
        if out.close {
            return Ok(());
        }
        if out.starttls {
            // Anything the client sent after STARTTLS before the handshake would be injected
            // plaintext (CVE-2011-0411 class): refuse.
            if !io.buffer().is_empty() {
                return Err(std::io::Error::other("data after STARTTLS"));
            }
            let (Some(t), Stream::Plain(tcp)) = (&tls, io.into_inner()) else {
                return Err(std::io::Error::other("STARTTLS without TLS"));
            };
            io = BufReader::new(handshake(app, h, t, tcp).await?);
            s.tls_started();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::config::NetworkMode;

    #[test]
    fn wanted_state() {
        let mut c = AppConfig::default();
        assert_eq!(want(&c, None), Want::Off);
        c.smtp.enabled = true;
        assert_eq!(want(&c, None), Want::NotManaged);
        c.network.mode = NetworkMode::ManagedWithNat;
        c.network.host_address = Ipv4Addr::new(192, 168, 137, 1);
        assert!(
            matches!(want(&c, None), Want::Listen(l) if l.addr == "192.168.137.1:25".parse().unwrap() && l.credentials.is_none())
        );
        c.smtp.require_auth = true;
        c.smtp.username = "nas".into();
        assert_eq!(want(&c, None), Want::NeedsPassword);
        assert!(
            matches!(want(&c, Some("pw".into())), Want::Listen(l) if l.credentials == Some(("nas".into(), "pw".into())))
        );
        c.network.mode = NetworkMode::Ics;
        assert_eq!(want(&c, None), Want::NotManaged);
    }

    /// A real conversation over TCP ends up in the notification store.
    #[tokio::test]
    async fn mail_becomes_a_notification() {
        use nlm_ipc::{Request, Response};
        let dir = std::env::temp_dir().join(format!("nlm-smtp-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let h = SmtpHandle::default();
        let mut events = app.subscribe();

        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let listen = Listen {
            addr,
            security: SmtpSecurity::None,
            credentials: None,
            access: local_access(),
            allow_legacy: true,
        };
        let task = tokio::spawn(accept_loop(app.clone(), h.clone(), l, listen, None));

        let c = TcpStream::connect(addr).await.unwrap();
        let (r, mut w) = c.into_split();
        let mut r = BufReader::new(r);
        let mut reply = String::new();
        let mut expect = async |r: &mut BufReader<_>, code: &str| {
            // Multi-line replies: read until "code SP".
            loop {
                reply.clear();
                r.read_line(&mut reply).await.unwrap();
                assert!(reply.starts_with(code), "expected {code}, got {reply}");
                if reply.as_bytes().get(3) == Some(&b' ') {
                    break;
                }
            }
        };
        expect(&mut r, "220").await;
        for (cmd, code) in [
            ("EHLO nas\r\n", "250"),
            ("AUTH PLAIN AGFkbWluAHg=\r\n", "235"),
            ("MAIL FROM:<nas@qnap>\r\n", "250"),
            ("RCPT TO:<me@pc>\r\n", "250"),
            ("DATA\r\n", "354"),
        ] {
            w.write_all(cmd.as_bytes()).await.unwrap();
            expect(&mut r, code).await;
        }
        w.write_all(b"Subject: [Error] RAID degraded\r\nMessage-ID: <1@nas>\r\n\r\nDisk 2 failed.\r\n.\r\n")
            .await
            .unwrap();
        expect(&mut r, "250").await;
        w.write_all(b"QUIT\r\n").await.unwrap();
        expect(&mut r, "221").await;

        let n = loop {
            if let Event::Notification(n) = events.recv().await.unwrap() {
                break n;
            }
        };
        assert_eq!(n.title, "[Error] RAID degraded");
        assert_eq!(n.severity, nlm_core::notification::Severity::Error);
        assert_eq!(h.status().received, 1);
        let Response::Notifications(list) = app.handle(Request::List(Default::default()), false).await else {
            panic!()
        };
        assert_eq!(list.len(), 1);
        task.abort();
        drop(app);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads one (possibly multi-line) reply and checks its code.
    async fn expect<R: AsyncBufReadExt + Unpin>(r: &mut R, code: &str) -> String {
        let mut all = String::new();
        loop {
            let mut line = String::new();
            r.read_line(&mut line).await.unwrap();
            assert!(line.starts_with(code), "expected {code}, got {line:?}");
            all.push_str(&line);
            if line.as_bytes().get(3) != Some(&b'-') {
                return all;
            }
        }
    }

    fn client_tls(cert: &[u8]) -> tokio_rustls::TlsConnector {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from(cert.to_vec()))
            .unwrap();
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        tokio_rustls::TlsConnector::from(Arc::new(cfg))
    }

    /// STARTTLS and implicit TLS with a required login, over real sockets.
    #[tokio::test]
    async fn tls_and_login() {
        let dir = std::env::temp_dir().join(format!("nlm-smtps-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let h = SmtpHandle::default();
        let name = rustls::pki_types::ServerName::IpAddress(Ipv4Addr::LOCALHOST.into());

        for security in [SmtpSecurity::StartTls, SmtpSecurity::Tls] {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let listen = Listen {
                addr: l.local_addr().unwrap(),
                security,
                credentials: Some(("nas".into(), "pw".into())),
                access: local_access(),
                allow_legacy: true,
            };
            let tls = tls_for(&app, &listen).await.unwrap().unwrap();
            let cert = app.secret(crate::tls::SECRET_CERT).unwrap();
            let task = tokio::spawn(accept_loop(app.clone(), h.clone(), l, listen.clone(), Some(tls)));
            let tcp = TcpStream::connect(listen.addr).await.unwrap();
            let connector = client_tls(&cert);
            let mut io = if security == SmtpSecurity::StartTls {
                let mut plain = BufReader::new(tcp);
                expect(&mut plain, "220").await;
                plain.get_mut().write_all(b"EHLO nas\r\n").await.unwrap();
                let ehlo = expect(&mut plain, "250").await;
                assert!(ehlo.contains("STARTTLS") && !ehlo.contains("AUTH"));
                plain.get_mut().write_all(b"MAIL FROM:<a>\r\n").await.unwrap();
                expect(&mut plain, "530").await;
                plain.get_mut().write_all(b"STARTTLS\r\n").await.unwrap();
                expect(&mut plain, "220").await;
                let t = connector.connect(name.clone(), plain.into_inner()).await.unwrap();
                BufReader::new(t)
            } else {
                let t = connector.connect(name.clone(), tcp).await.unwrap();
                let mut r = BufReader::new(t);
                expect(&mut r, "220").await;
                r
            };
            io.get_mut().write_all(b"EHLO nas\r\n").await.unwrap();
            let ehlo = expect(&mut io, "250").await;
            assert!(ehlo.contains("AUTH PLAIN") && !ehlo.contains("STARTTLS"));
            io.get_mut().write_all(b"MAIL FROM:<a>\r\n").await.unwrap();
            expect(&mut io, "530").await;
            // "\0nas\0bad", then "\0nas\0pw".
            io.get_mut().write_all(b"AUTH PLAIN AG5hcwBiYWQ=\r\n").await.unwrap();
            expect(&mut io, "535").await;
            io.get_mut().write_all(b"AUTH PLAIN AG5hcwBwdw==\r\n").await.unwrap();
            expect(&mut io, "235").await;
            for (cmd, code) in [
                ("MAIL FROM:<nas@q>\r\n", "250"),
                ("RCPT TO:<me@pc>\r\n", "250"),
                ("DATA\r\n", "354"),
                ("Subject: tls\r\n\r\nhi\r\n.\r\n", "250"),
                ("QUIT\r\n", "221"),
            ] {
                io.get_mut().write_all(cmd.as_bytes()).await.unwrap();
                expect(&mut io, code).await;
            }
            task.abort();
        }
        assert_eq!(h.status().received, 2);
        drop(app);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tests connect from 127.0.0.1: "this PC" allowed.
    fn local_access() -> Access {
        let mut c = AppConfig::default();
        c.senders.allow_local = true;
        Access::from_config(&c)
    }

    /// The real supervisor: an allow-list change through SetConfig applies to the next
    /// connection (2026-11-22: the self-test saw a mail accepted 2 s after the change).
    #[tokio::test(flavor = "multi_thread")]
    async fn supervisor_follows_allow_list() {
        use nlm_ipc::{Request, Response};
        let dir = std::env::temp_dir().join(format!("nlm-smtpsv-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let (_stop_tx, stop) = watch::channel(false);
        let h = start(app.clone(), stop);
        app.attach_smtp(h.clone());
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let mut cfg = app.config().await;
        cfg.network.mode = NetworkMode::ManagedOnly;
        cfg.network.host_address = Ipv4Addr::new(127, 0, 0, 1);
        cfg.network.prefix_len = 8;
        cfg.network.dhcp.range_start = Ipv4Addr::new(127, 0, 0, 100);
        cfg.network.dhcp.range_end = Ipv4Addr::new(127, 0, 0, 199);
        cfg.smtp.enabled = true;
        cfg.smtp.port = port;
        cfg.senders.allow_local = true;
        assert!(matches!(
            app.handle(Request::SetConfig(cfg.clone()), true).await,
            Response::Ok
        ));
        let addr: SocketAddr = (Ipv4Addr::LOCALHOST, port).into();
        let mut ok = false;
        for _ in 0..50 {
            if h.status().state == SmtpState::Listening {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(ok, "{:?}", h.status());
        let mut kept = BufReader::new(TcpStream::connect(addr).await.unwrap());
        expect(&mut kept, "220").await;
        kept.get_mut().write_all(b"EHLO x\r\n").await.unwrap();
        expect(&mut kept, "250").await;
        cfg.senders.allow_local = false;
        assert!(matches!(app.handle(Request::SetConfig(cfg), true).await, Response::Ok));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut r = BufReader::new(TcpStream::connect(addr).await.unwrap());
        expect(&mut r, "554").await;
        // A connection opened before the change cannot deliver either.
        for (cmd, code) in [
            ("MAIL FROM:<a>\r\n", "250"),
            ("RCPT TO:<b>\r\n", "250"),
            ("DATA\r\n", "354"),
            ("Subject: x\r\n\r\n.\r\n", "554"),
        ] {
            kept.get_mut().write_all(cmd.as_bytes()).await.unwrap();
            expect(&mut kept, code).await;
        }
        assert_eq!(h.status().received, 0);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The NAS set to SSL/TLS against a plain receiver: reported, not answered with 500s.
    #[tokio::test]
    async fn tls_on_a_plain_port_is_explained() {
        let dir = std::env::temp_dir().join(format!("nlm-smtpp-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let h = SmtpHandle::default();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = Listen {
            addr: l.local_addr().unwrap(),
            security: SmtpSecurity::None,
            credentials: None,
            access: local_access(),
            allow_legacy: true,
        };
        let task = tokio::spawn(accept_loop(app.clone(), h.clone(), l, listen.clone(), None));
        let mut c = TcpStream::connect(listen.addr).await.unwrap();
        c.write_all(&[0x16, 0x03, 0x01, 0x00, 0x05, 0x01, 0, 0, 1, 0])
            .await
            .unwrap();
        for _ in 0..50 {
            if h.status().last_error.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(h.status().last_error.unwrap().contains("TLS on a plain port"));
        task.abort();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refused_senders_and_lockout() {
        let dir = std::env::temp_dir().join(format!("nlm-smtpr-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let mut events = app.subscribe();

        // Not allowed (default policy: only fixed devices, not this PC).
        let h = SmtpHandle::default();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = Listen {
            addr: l.local_addr().unwrap(),
            security: SmtpSecurity::None,
            credentials: None,
            access: Access::from_config(&AppConfig::default()),
            allow_legacy: true,
        };
        let task = tokio::spawn(accept_loop(app.clone(), h.clone(), l, listen.clone(), None));
        let mut r = BufReader::new(TcpStream::connect(listen.addr).await.unwrap());
        expect(&mut r, "554").await;
        let n = loop {
            if let Event::Notification(n) = events.recv().await.unwrap() {
                break n;
            }
        };
        assert!(
            n.title.contains("127.0.0.1") && n.tags.contains(&"security".to_string()),
            "{n:?}"
        );
        assert_eq!(h.status().refused, 1);
        task.abort();

        // Allowed, but wrong passwords lock the address out across connections.
        let h = SmtpHandle::default();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = Listen {
            credentials: Some(("u".into(), "p".into())),
            access: local_access(),
            addr: l.local_addr().unwrap(),
            ..listen
        };
        let task = tokio::spawn(accept_loop(app.clone(), h.clone(), l, listen.clone(), None));
        let mut locked = false;
        for _ in 0..3 {
            let mut r = BufReader::new(TcpStream::connect(listen.addr).await.unwrap());
            expect(&mut r, "220").await;
            r.get_mut().write_all(b"EHLO x\r\n").await.unwrap();
            expect(&mut r, "250").await;
            for _ in 0..3 {
                // "\0u\0x"
                r.get_mut().write_all(b"AUTH PLAIN AHUAeA==\r\n").await.unwrap();
                let mut line = String::new();
                r.read_line(&mut line).await.unwrap();
                if line.starts_with("421") {
                    locked = line.contains("failed logins");
                    break;
                }
            }
            if locked {
                break;
            }
        }
        assert!(locked, "locked after {} failures", crate::access::MAX_LOGIN_FAILURES);
        let mut r = BufReader::new(TcpStream::connect(listen.addr).await.unwrap());
        expect(&mut r, "554").await;
        task.abort();

        // An allow-list change applies to the next connection, on the same socket.
        let h = SmtpHandle::default();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = Listen {
            credentials: None,
            addr: l.local_addr().unwrap(),
            ..listen
        };
        let task = tokio::spawn(accept_loop(app.clone(), h.clone(), l, listen.clone(), None));
        let mut r = BufReader::new(TcpStream::connect(listen.addr).await.unwrap());
        expect(&mut r, "220").await;
        *h.access.lock().unwrap() = Access::from_config(&AppConfig::default());
        let mut r = BufReader::new(TcpStream::connect(listen.addr).await.unwrap());
        expect(&mut r, "554").await;
        task.abort();
        drop(app);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }
}
