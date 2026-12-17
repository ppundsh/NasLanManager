//! Service state and request handling, independent of the transport.

use crate::dhcp::DhcpHandle;
use crate::smtp::SmtpHandle;
use crate::{now, paths};
use log::{error, info, warn};
use nlm_core::config::AppConfig;
use nlm_core::notification::{NewNotification, Source};
use nlm_ipc::{ErrorCode, Event, Request, Response, ServiceStatus, PROTOCOL_VERSION};
use nlm_store::{InsertOutcome, Store, StoreKey};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard};
use tokio::sync::{broadcast, RwLock};

/// History answers include the sample just before their period when it is at most this old
/// (the charts start their lines at the left edge; longer means the service was stopped).
const HISTORY_LEAD: i64 = 30 * 60;

/// Duplicates with the same dedupe key within this window are merged.
pub const DEDUPE_WINDOW_SECS: i64 = 300;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("store: {0}")]
    Store(#[from] nlm_store::StoreError),
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("config: {0}")]
    Config(#[from] serde_json::Error),
}

pub struct App {
    store: Mutex<Store>,
    config: RwLock<AppConfig>,
    config_path: PathBuf,
    data_dir: PathBuf,
    events: broadcast::Sender<Event>,
    started_at: i64,
    /// Attached by the service after start (absent in tests and while starting).
    dhcp: Mutex<Option<DhcpHandle>>,
    /// One network change at a time.
    net_lock: tokio::sync::Mutex<()>,
    smtp: Mutex<Option<SmtpHandle>>,
    syslog: Mutex<Option<crate::syslog::SyslogHandle>>,
    snmp: Mutex<Option<crate::snmp::SnmpHandle>>,
    ntp: Mutex<Option<crate::ntp::NtpHandle>>,
    webhook: Mutex<Option<crate::webhook::WebhookHandle>>,
    forward: Mutex<Option<crate::forward::ForwardHandle>>,
    ups: Mutex<Option<crate::ups::UpsHandle>>,
    nas: Mutex<Option<crate::nas::NasHandle>>,
    guard: Mutex<Option<crate::guard::GuardHandle>>,
    /// Held across read, change, save and publish of the configuration, so a non-admin
    /// `SetRetention` cannot interleave with an admin's `SetConfig` and undo it (M4).
    config_write: tokio::sync::Mutex<()>,
    /// L2: outbound requests from non-administrators, per kind and minute.
    outbound_rate: Mutex<nlm_core::guard::RateLimiter>,
    /// Expensive requests running now ([`App::single`]).
    busy: Mutex<std::collections::HashSet<&'static str>>,
    /// When the NAS / UPS credentials were last set (for [`FRESH_SECS`]).
    fresh: Mutex<[i64; 2]>,
    /// Processes allowed to run UPS instant commands unelevated: pid → (start time, expiry).
    grants: Mutex<std::collections::HashMap<u32, (u64, i64)>>,
}

#[cfg(windows)]
pub fn process_started(pid: u32) -> Option<u64> {
    nlm_ipc::pipe::process_started(pid)
}
/// Off Windows (tests): any running id counts, started at 0.
#[cfg(not(windows))]
pub fn process_started(pid: u32) -> Option<u64> {
    (pid != 0).then_some(0)
}

/// Stored device credentials are bound to the address they were entered for: when the
/// address changes without them being entered again, they are deleted
/// (docs/security-review.zh-TW.md F1b). (secret holding the binding, secrets bound).
const BINDINGS: [(&str, &[&str]); 2] = [
    ("bind.nas", &[crate::nas::SECRET_USERNAME, crate::nas::SECRET_PASSWORD]),
    ("bind.ups", &[crate::ups::SECRET_PASSWORD]),
];
/// Credentials set this long before a configuration save belong to that save (nlm-cli sets
/// the secrets first, then the configuration).
const FRESH_SECS: i64 = 120;

/// What credentials of binding `i` are for, in `cfg`.
fn bind_target(i: usize, cfg: &AppConfig) -> String {
    match i {
        // Turning certificate checks off also counts as another destination (F1b): with it
        // off, anyone on the path could take the credentials.
        // Only for https: plain http has no certificate to check.
        0 => {
            let url = cfg.nas.url.trim().trim_end_matches('/').to_ascii_lowercase();
            if cfg.nas.verify_tls || !url.starts_with("https://") {
                url
            } else {
                format!("{url} (unverified)")
            }
        }
        _ => format!("{}:{}", cfg.ups.host.trim().to_ascii_lowercase(), cfg.ups.port),
    }
}

/// Deletes the credentials of every binding whose address is no longer `cfg`'s; records the
/// address for fresh ones and for credentials stored before bindings existed.
fn enforce_bindings(store: &Store, cfg: &AppConfig, fresh: &[bool; 2]) -> Result<(), AppError> {
    for (i, (bind, secrets)) in BINDINGS.iter().enumerate() {
        let target = bind_target(i, cfg);
        let bound = store
            .get_secret(bind)?
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let has = secrets.iter().any(|s| store.get_secret(s).ok().flatten().is_some());
        if !has {
            store.delete_secret(bind)?;
            continue;
        }
        match bound {
            Some(b) if b == target => {}
            // Certificate checks turned on (safer), or the setting is moot (http): kept.
            Some(b) if b.strip_suffix(" (unverified)") == Some(target.as_str()) => {
                store.put_secret(bind, target.as_bytes())?
            }
            Some(_) if !fresh[i] => {
                for s in *secrets {
                    store.delete_secret(s)?;
                }
                store.delete_secret(bind)?;
                warn!("{bind}: the address changed: stored credentials deleted, enter them again");
            }
            _ => store.put_secret(bind, target.as_bytes())?,
        }
    }
    Ok(())
}

/// Outbound requests a non-administrator may make per kind and minute.
const OUTBOUND_PER_MINUTE: u32 = 20;

/// Held while a [`App::single`] request runs.
struct Busy<'a> {
    app: &'a App,
    what: &'static str,
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.app
            .busy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(self.what);
    }
}

/// How long a [`Request::GrantUpsCommands`] lasts without use.
pub const GRANT_IDLE: i64 = 15 * 60;

impl App {
    pub async fn open(data_dir: &Path, key: &StoreKey) -> Result<Arc<Self>, AppError> {
        let store = Store::open(paths::db_path(data_dir), key)?;
        info!("database: {}", store.engine());
        let config_path = paths::config_path(data_dir);
        let mut config = load_config(&config_path)?;
        // The NAS user name used to be in the configuration; it belongs in the encrypted store.
        let legacy = std::mem::take(&mut config.nas.legacy_username);
        if !legacy.trim().is_empty() {
            if store.get_secret(crate::nas::SECRET_USERNAME)?.is_none() {
                store.put_secret(crate::nas::SECRET_USERNAME, legacy.trim().as_bytes())?;
            }
            save_config(&config_path, &config)?;
            info!("nas: user name moved from the configuration to the encrypted store");
        }
        // The configuration file may have been edited: credentials stay with their address.
        enforce_bindings(&store, &config, &[false; 2])?;
        crate::guard::set_config(config.guard);
        let (events, _) = broadcast::channel(256);
        Ok(Arc::new(Self {
            store: Mutex::new(store),
            config: RwLock::new(config),
            config_path,
            data_dir: data_dir.to_path_buf(),
            events,
            started_at: now(),
            dhcp: Mutex::new(None),
            net_lock: tokio::sync::Mutex::new(()),
            smtp: Mutex::new(None),
            syslog: Mutex::new(None),
            snmp: Mutex::new(None),
            ntp: Mutex::new(None),
            webhook: Mutex::new(None),
            forward: Mutex::new(None),
            ups: Mutex::new(None),
            nas: Mutex::new(None),
            fresh: Mutex::new([0; 2]),
            guard: Mutex::new(None),
            busy: Mutex::new(std::collections::HashSet::new()),
            outbound_rate: Mutex::new(nlm_core::guard::RateLimiter::new(60_000, OUTBOUND_PER_MINUTE, 16)),
            config_write: tokio::sync::Mutex::new(()),
            grants: Mutex::new(std::collections::HashMap::new()),
        }))
    }

    /// Store access is synchronous and short; the guard must never be held across an
    /// `.await` (std's guard is `!Send`, so the compiler enforces this in spawned tasks).
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// For components that announce changes themselves (the DHCP thread).
    pub fn event_sender(&self) -> broadcast::Sender<Event> {
        self.events.clone()
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Waits (up to `max`) for a running network change to finish, so a service stop never
    /// cuts a mode switch in half (the installer restarted the service during one, 2026-11-21).
    pub async fn wait_network_idle(&self, max: std::time::Duration) {
        let _ = tokio::time::timeout(max, self.net_lock.lock()).await;
    }

    pub fn attach_dhcp(&self, h: DhcpHandle) {
        *self.dhcp.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    /// A secret from the encrypted store (None when missing or unreadable).
    pub fn secret(&self, name: &str) -> Option<Vec<u8>> {
        self.store().get_secret(name).ok().flatten()
    }

    /// Stores (Some) or deletes (None) a secret.
    pub fn set_secret(&self, name: &str, value: Option<&[u8]>) -> Result<(), String> {
        let store = self.store();
        match value {
            Some(v) => store.put_secret(name, v),
            None => store.delete_secret(name),
        }
        .map_err(|e| e.to_string())
    }

    pub fn attach_ntp(&self, h: crate::ntp::NtpHandle) {
        *self.ntp.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn ntp(&self) -> Option<crate::ntp::NtpHandle> {
        self.ntp.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_snmp(&self, h: crate::snmp::SnmpHandle) {
        *self.snmp.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn snmp(&self) -> Option<crate::snmp::SnmpHandle> {
        self.snmp.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_guard(&self, h: crate::guard::GuardHandle) {
        *self.guard.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn guard(&self) -> Option<crate::guard::GuardHandle> {
        self.guard.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_nas(&self, h: crate::nas::NasHandle) {
        *self.nas.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn nas(&self) -> Option<crate::nas::NasHandle> {
        self.nas.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_ups(&self, h: crate::ups::UpsHandle) {
        *self.ups.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    pub fn ups_handle(&self) -> Option<crate::ups::UpsHandle> {
        self.ups()
    }

    fn ups(&self) -> Option<crate::ups::UpsHandle> {
        self.ups.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_forward(&self, h: crate::forward::ForwardHandle) {
        *self.forward.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn forward(&self) -> Option<crate::forward::ForwardHandle> {
        self.forward.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_webhook(&self, h: crate::webhook::WebhookHandle) {
        *self.webhook.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn webhook(&self) -> Option<crate::webhook::WebhookHandle> {
        self.webhook.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_syslog(&self, h: crate::syslog::SyslogHandle) {
        *self.syslog.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn syslog(&self) -> Option<crate::syslog::SyslogHandle> {
        self.syslog.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn attach_smtp(&self, h: SmtpHandle) {
        *self.smtp.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }

    fn smtp(&self) -> Option<SmtpHandle> {
        self.smtp.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn dhcp(&self) -> Option<DhcpHandle> {
        self.dhcp.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub async fn config(&self) -> AppConfig {
        self.config.read().await.clone()
    }

    /// Entry point for every receiver: rules, store, queue forwards, then announce.
    pub async fn ingest(&self, mut n: NewNotification) -> Result<InsertOutcome, AppError> {
        let forward = self.config.read().await.forward.clone();
        let probe = nlm_core::notification::Notification {
            id: 0,
            received_at: n.received_at,
            source: n.source,
            origin: n.origin.clone(),
            severity: n.severity,
            title: n.title.clone(),
            body: n.body.clone(),
            tags: n.tags.clone(),
            folder: nlm_core::notification::Folder::Inbox,
            read: false,
            pinned: false,
            read_at: None,
            archived_at: None,
            dedupe_key: None,
        };
        let mut d = forward.decide(&probe, crate::forward::local_now());
        if n.tags.iter().any(|t| t == nlm_core::forward::FORWARDED_TAG) {
            d.forward.clear();
        }
        if d.quiet && !n.tags.iter().any(|t| t == nlm_core::forward::QUIET_TAG) {
            n.tags.push(nlm_core::forward::QUIET_TAG.into());
        }
        let t = now();
        let (outcome, stored, counts, queued) = {
            let store = self.store();
            let outcome = store.insert_notification(n, DEDUPE_WINDOW_SECS)?;
            let id = outcome.id();
            // Also for a merged repeat (which comes back unread into the inbox).
            if d.mark_read {
                store.set_read(&[id], true, t)?;
            }
            if d.archive {
                store.archive(&[id], t)?;
            }
            let stored = store.get_notification(id)?;
            let mut queued = 0;
            // A repeat within the dedupe window is not forwarded again.
            if let (InsertOutcome::Inserted(_), Some(s)) = (outcome, &stored) {
                let msg = nlm_core::forward::Outgoing::from_notification(s);
                for c in &d.forward {
                    store.enqueue_delivery(c, &msg, t)?;
                    queued += 1;
                }
            }
            // Why something was (not) forwarded, for the log (titles are escaped by it).
            if !forward.rules.is_empty() {
                let what = format!("{:?} {:?} {:?}", probe.source, probe.severity, probe.title);
                match (&outcome, d.matched.is_empty(), queued) {
                    (InsertOutcome::Inserted(_), true, _) => info!("forward: no rule matched {what}"),
                    (InsertOutcome::Inserted(_), false, 0) => {
                        info!(
                            "forward: rules {:?} matched {what}; no enabled channel to send to",
                            d.matched
                        )
                    }
                    (InsertOutcome::Inserted(_), false, n) => {
                        info!(
                            "forward: rules {:?} matched {what}; queued for {n} channel(s)",
                            d.matched
                        )
                    }
                    _ => info!("forward: {what} repeats one from the last 5 minutes: not forwarded again"),
                }
            }
            (outcome, stored, store.counts()?, queued)
        };
        if queued > 0 {
            if let Some(f) = self.forward() {
                f.nudge();
            }
        }
        if let Some(n) = stored {
            let _ = self.events.send(Event::Notification(n));
        }
        let _ = self.events.send(Event::Counts(counts));
        Ok(outcome)
    }

    pub async fn retention_tick(&self) {
        let policy = self.config.read().await.retention;
        let result = {
            let store = self.store();
            store
                .apply_retention(&policy, now())
                .and_then(|r| Ok((r, store.counts()?)))
        };
        match result {
            Ok((r, counts)) if r.archived > 0 || r.deleted > 0 => {
                info!("retention: archived {}, deleted {}", r.archived, r.deleted);
                let _ = self.events.send(Event::Counts(counts));
            }
            Ok(_) => {}
            Err(e) => error!("retention failed: {e}"),
        }
    }

    fn announce_counts(&self, store: &Store) {
        if let Ok(c) = store.counts() {
            let _ = self.events.send(Event::Counts(c));
        }
    }

    /// A test that would send a stored secret somewhere other than the configured device.
    /// Any interactive user may run tests, but stored passwords only go where an
    /// administrator configured them (else: a local user could collect the NAS admin password
    /// with a server of their own, docs/security-review.zh-TW.md F1).
    async fn stored_secret_elsewhere(&self, req: &Request) -> Option<&'static str> {
        let cfg = self.config.read().await;
        let same_url = |a: &str, b: &str| {
            a.trim()
                .trim_end_matches('/')
                .eq_ignore_ascii_case(b.trim().trim_end_matches('/'))
        };
        match req {
            Request::NasTest {
                url,
                username,
                password,
                verify_tls,
            } if username.is_none() || password.is_none() => {
                // Plain http has no certificate check to turn off.
                let https = url.trim().to_ascii_lowercase().starts_with("https://");
                let configured = same_url(url, &cfg.nas.url) && (*verify_tls || !cfg.nas.verify_tls || !https);
                (!configured).then_some(
                    "the stored NAS account is only sent to the configured address; type the user name and password to test another one",
                )
            }
            Request::UpsTest {
                host,
                port,
                password: None,
                ..
            } => {
                let configured = host.trim().eq_ignore_ascii_case(cfg.ups.host.trim()) && *port == cfg.ups.port;
                (!configured).then_some(
                    "the stored NUT password is only sent to the configured server; type it to test another one",
                )
            }
            _ => None,
        }
    }

    /// A slot for an expensive request that runs once at a time; None while one runs.
    fn single(&self, what: &'static str) -> Option<Busy<'_>> {
        let mut b = self.busy.lock().unwrap_or_else(|p| p.into_inner());
        b.insert(what).then_some(Busy { app: self, what })
    }

    /// Records a grant for process `pid` started at `started`.
    pub fn grant(&self, pid: u32, started: u64) {
        let mut g = self.grants.lock().unwrap_or_else(|p| p.into_inner());
        let t = now();
        g.retain(|_, (_, exp)| *exp > t);
        g.insert(pid, (started, t + GRANT_IDLE));
    }

    /// Whether process `pid` (started at `started`) holds a live grant; using it renews it.
    pub fn granted(&self, pid: u32, started: u64) -> bool {
        let mut g = self.grants.lock().unwrap_or_else(|p| p.into_inner());
        let t = now();
        match g.get_mut(&pid) {
            Some((s, exp)) if *s == started && *exp > t => {
                *exp = t + GRANT_IDLE;
                true
            }
            _ => false,
        }
    }

    /// Handles one request. `elevated` tells whether the caller runs as administrator.
    pub async fn handle(&self, req: Request, elevated: bool) -> Response {
        if req.requires_admin() && !elevated {
            return Response::error(
                ErrorCode::Forbidden,
                "this request needs an administrator (elevated) client",
            );
        }
        if !elevated {
            if let Some(why) = self.stored_secret_elsewhere(&req).await {
                return Response::error(ErrorCode::Forbidden, why);
            }
            if req.targets_this_pc() {
                return Response::error(
                    ErrorCode::Forbidden,
                    "tests against this PC itself need an administrator (elevated) client",
                );
            }
            if let Some(kind) = req.outbound_kind() {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let mut rate = self.outbound_rate.lock().unwrap_or_else(|p| p.into_inner());
                if !rate.allow(kind, ms) {
                    return Response::error(
                        ErrorCode::BadRequest,
                        format!("too many {kind} requests; wait a minute"),
                    );
                }
            }
        }
        match self.dispatch(req).await {
            Ok(r) => r,
            Err(e) => {
                warn!("request failed: {e}");
                Response::error(ErrorCode::Internal, e.to_string())
            }
        }
    }

    async fn dispatch(&self, req: Request) -> Result<Response, AppError> {
        let t = now();
        Ok(match req {
            Request::Hello { protocol, .. } if protocol != PROTOCOL_VERSION => Response::error(
                ErrorCode::Incompatible,
                format!("service speaks protocol {PROTOCOL_VERSION}, client {protocol}"),
            ),
            Request::Hello { .. } => Response::Hello {
                server: env!("CARGO_PKG_VERSION").into(),
                protocol: PROTOCOL_VERSION,
            },
            Request::Status => {
                let network_mode = self.config.read().await.network.mode;
                let counts = self.store().counts()?;
                Response::Status(ServiceStatus {
                    version: env!("CARGO_PKG_VERSION").into(),
                    protocol: PROTOCOL_VERSION,
                    started_at: self.started_at,
                    data_dir: self.data_dir.display().to_string(),
                    counts,
                    network_mode,
                })
            }
            Request::Counts => Response::Counts(self.store().counts()?),
            Request::List(q) => Response::Notifications(self.store().list_notifications(&q)?),
            Request::Get { id } => Response::Notification(self.store().get_notification(id)?),
            Request::GetRaw { id } => Response::Raw(self.store().get_raw(id)?),
            Request::SetRead { ids, read } => self.mutate(|s| s.set_read(&ids, read, t))?,
            Request::MarkAllRead => self.mutate(|s| s.mark_all_read(t))?,
            Request::SetPinned { ids, pinned } => self.mutate(|s| s.set_pinned(&ids, pinned))?,
            Request::Archive { ids } => self.mutate(|s| s.archive(&ids, t))?,
            Request::Unarchive { ids } => self.mutate(|s| s.unarchive(&ids))?,
            Request::Delete { ids } => self.mutate(|s| s.delete(&ids))?,
            Request::ArchiveMatching(q) => self.mutate(|s| s.archive_matching(&q, t))?,
            Request::DeleteMatching(q) => self.mutate(|s| s.delete_matching(&q))?,
            Request::ApplyRetention => {
                let policy = self.config.read().await.retention;
                let store = self.store();
                let r = store.apply_retention(&policy, t)?;
                self.announce_counts(&store);
                Response::Retention(r)
            }
            Request::GetConfig => Response::Config(self.config.read().await.clone()),
            Request::SetConfig(cfg) => {
                let _w = self.config_write.lock().await;
                let managed = matches!(
                    cfg.network.mode,
                    nlm_core::config::NetworkMode::ManagedOnly | nlm_core::config::NetworkMode::ManagedWithNat
                );
                let issues = cfg.network.issues();
                if managed && !issues.is_empty() {
                    let text: Vec<String> = issues.iter().map(|i| i.describe(false)).collect();
                    return Ok(Response::error(ErrorCode::BadRequest, text.join("; ")));
                }
                if let Some(e) = cfg.snmp.v3.issue() {
                    return Ok(Response::error(ErrorCode::BadRequest, e));
                }
                if let Some(e) = cfg
                    .ups
                    .issue()
                    .or(cfg.nas.issue())
                    .or(cfg.updates.issue())
                    .or(cfg.guard.issue())
                    .or(cfg.port_conflict())
                {
                    return Ok(Response::error(ErrorCode::BadRequest, e));
                }
                let issues = cfg.forward.issues();
                if !issues.is_empty() {
                    return Ok(Response::error(ErrorCode::BadRequest, issues.join("; ")));
                }
                save_config(&self.config_path, &cfg)?;
                crate::guard::set_config(cfg.guard);
                {
                    let f = *self.fresh.lock().unwrap_or_else(|p| p.into_inner());
                    let fresh = [t - f[0] <= FRESH_SECS, t - f[1] <= FRESH_SECS];
                    enforce_bindings(&self.store(), &cfg, &fresh)?;
                    *self.fresh.lock().unwrap_or_else(|p| p.into_inner()) = [0; 2];
                }
                if let Some(d) = self.dhcp() {
                    d.reconfigure(cfg.network.clone());
                }
                *self.config.write().await = cfg;
                if let Some(s) = self.smtp() {
                    s.nudge();
                }
                if let Some(s) = self.syslog() {
                    s.nudge();
                }
                if let Some(s) = self.ntp() {
                    s.nudge();
                }
                if let Some(s) = self.snmp() {
                    s.nudge();
                }
                if let Some(s) = self.webhook() {
                    s.nudge();
                }
                if let Some(s) = self.forward() {
                    s.nudge();
                }
                if let Some(s) = self.ups() {
                    s.nudge();
                }
                if let Some(s) = self.nas() {
                    s.nudge();
                }
                info!("configuration updated");
                Response::Ok
            }
            Request::SetSmtpPassword(p) => {
                self.set_secret(crate::smtp::SECRET_PASSWORD, p.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                if let Some(s) = self.smtp() {
                    s.nudge();
                }
                info!("smtp password {}", if p.is_some() { "set" } else { "cleared" });
                Response::Ok
            }
            Request::SetSnmpPasswords { auth, privacy } => {
                let short = |p: &Option<Option<String>>| matches!(p, Some(Some(p)) if p.chars().count() < nlm_core::usm::MIN_PASSWORD);
                if short(&auth) || short(&privacy) {
                    return Ok(Response::error(
                        ErrorCode::BadRequest,
                        format!(
                            "SNMPv3 passwords need at least {} characters",
                            nlm_core::usm::MIN_PASSWORD
                        ),
                    ));
                }
                for (name, p) in [
                    (crate::snmp::SECRET_V3_AUTH, &auth),
                    (crate::snmp::SECRET_V3_PRIV, &privacy),
                ] {
                    if let Some(p) = p {
                        self.set_secret(name, p.as_deref().map(str::as_bytes))
                            .map_err(std::io::Error::other)?;
                        info!("{name} {}", if p.is_some() { "set" } else { "cleared" });
                    }
                }
                if let Some(s) = self.snmp() {
                    s.nudge();
                }
                Response::Ok
            }
            Request::SetWebhookToken(t) => {
                if let Some(e) = t.as_deref().and_then(nlm_core::token::token_issue) {
                    return Ok(Response::error(ErrorCode::BadRequest, e));
                }
                self.set_secret(crate::webhook::SECRET_TOKEN, t.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                if let Some(s) = self.webhook() {
                    s.nudge();
                }
                info!("webhook token {}", if t.is_some() { "set" } else { "cleared" });
                Response::Ok
            }
            Request::UpdateCheck => match crate::update::check().await {
                Ok(i) => Response::Update(i),
                Err(e) => Response::error(ErrorCode::BadRequest, e),
            },
            Request::UpdateDownload => {
                // One at a time (any local user can ask; each buffers up to 256 MB, M3).
                let Some(_busy) = self.single("update") else {
                    return Ok(Response::error(ErrorCode::BadRequest, "a download is already running"));
                };
                match crate::update::download(self).await {
                    Ok(p) => Response::UpdateReady(p.display().to_string()),
                    Err(e) => Response::error(ErrorCode::BadRequest, e),
                }
            }
            Request::GuardStatus => Response::Guard(Box::new(self.guard().map(|g| g.status()).unwrap_or_default())),
            Request::NasStatus => Response::Nas(Box::new(self.nas().map(|n| n.status()).unwrap_or_default())),
            Request::NasRefresh => {
                if let Some(n) = self.nas() {
                    n.nudge();
                }
                Response::Ok
            }
            Request::NasTest {
                url,
                username,
                password,
                verify_tls,
            } => {
                let stored = |name| {
                    self.secret(name)
                        .map(|v| String::from_utf8_lossy(&v).into_owned())
                        .unwrap_or_default()
                };
                let password = password.unwrap_or_else(|| stored(crate::nas::SECRET_PASSWORD));
                let username = username.unwrap_or_else(|| stored(crate::nas::SECRET_USERNAME));
                let cfg = nlm_core::nas::NasConfig {
                    enabled: true,
                    url,
                    verify_tls,
                    ..Default::default()
                };
                if let Some(e) = cfg.issue().or(nlm_core::nas::username_issue(&username)) {
                    return Ok(Response::error(ErrorCode::BadRequest, e));
                }
                match crate::nas::read_once(&cfg, username.trim(), &password).await {
                    Ok(st) => Response::Nas(Box::new(st)),
                    Err(e) => Response::error(ErrorCode::BadRequest, e),
                }
            }
            Request::NasProbe => {
                let stored = |name| {
                    self.secret(name)
                        .map(|v| String::from_utf8_lossy(&v).into_owned())
                        .unwrap_or_default()
                };
                let cfg = self.config.read().await.nas.clone();
                let (user, pw) = (stored(crate::nas::SECRET_USERNAME), stored(crate::nas::SECRET_PASSWORD));
                if cfg.url.is_empty() || user.is_empty() || pw.is_empty() {
                    return Ok(Response::error(
                        ErrorCode::BadRequest,
                        "save the NAS address and account first",
                    ));
                }
                let out = paths::log_dir(&self.data_dir).join(format!("nas-probe-{}.txt", now()));
                match crate::nas::probe(&cfg, &user, &pw, &out).await {
                    Ok(summary) => {
                        info!("nas probe: {summary}");
                        Response::Names(vec![summary])
                    }
                    Err(e) => Response::error(ErrorCode::BadRequest, e),
                }
            }
            Request::SetNasUsername(u) => {
                let u = u.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
                if let Some(e) = u.as_deref().and_then(nlm_core::nas::username_issue) {
                    return Ok(Response::error(ErrorCode::BadRequest, e));
                }
                self.set_secret(crate::nas::SECRET_USERNAME, u.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                self.fresh.lock().unwrap_or_else(|p| p.into_inner())[0] = t;
                if let Some(n) = self.nas() {
                    n.nudge();
                }
                info!("nas user name {}", if u.is_some() { "set" } else { "cleared" });
                Response::Ok
            }
            Request::SetNasPassword(p) => {
                self.set_secret(crate::nas::SECRET_PASSWORD, p.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                self.fresh.lock().unwrap_or_else(|p| p.into_inner())[0] = t;
                if let Some(n) = self.nas() {
                    n.nudge();
                }
                info!("nas password {}", if p.is_some() { "set" } else { "cleared" });
                Response::Ok
            }
            Request::UpsStatus => Response::Ups(Box::new(self.ups().map(|u| u.status()).unwrap_or_default())),
            Request::UpsTest {
                host,
                port,
                ups,
                username,
                password,
            } => {
                let password = password.unwrap_or_else(|| {
                    self.secret(crate::ups::SECRET_PASSWORD)
                        .map(|v| String::from_utf8_lossy(&v).into_owned())
                        .unwrap_or_default()
                });
                match crate::ups::test(&host, port, &ups, &username, &password).await {
                    Ok(names) => Response::Names(names),
                    Err(e) => Response::error(ErrorCode::BadRequest, e),
                }
            }
            Request::UpsScan(prefix) => {
                let Some(_busy) = self.single("scan") else {
                    return Ok(Response::error(ErrorCode::BadRequest, "a search is already running"));
                };
                match crate::ups::scan(&prefix).await {
                    Ok(v) => Response::Names(v),
                    Err(e) => Response::error(ErrorCode::BadRequest, e),
                }
            }
            Request::UpsCommands => match crate::ups::commands(self, None).await {
                Ok(v) => Response::Names(v),
                Err(e) => Response::error(ErrorCode::BadRequest, e),
            },
            Request::GrantUpsCommands { pid } => match process_started(pid) {
                Some(started) => {
                    self.grant(pid, started);
                    info!(
                        "ups: instant commands granted to process {pid} ({} min idle)",
                        GRANT_IDLE / 60
                    );
                    Response::Ok
                }
                None => Response::error(ErrorCode::BadRequest, format!("no process {pid}")),
            },
            Request::UpsRun(cmd) => match crate::ups::commands(self, Some(&cmd)).await {
                Ok(_) => Response::Ok,
                Err(e) => Response::error(ErrorCode::BadRequest, e),
            },
            Request::UpsHistory { hours, max } => {
                let since = t - hours.clamp(1, 24 * 400) as i64 * 3600;
                let store = self.store();
                let samples = store.ups_history_window(since, i64::MAX, max.clamp(10, 5000) as usize, HISTORY_LEAD)?;
                let stats = store.ups_stats(since)?;
                Response::UpsHistory { samples, stats }
            }
            Request::UpsHistoryRange { from, to, max } => {
                let to = to.min(t);
                let from = from.clamp(t - 400 * 86_400, to);
                let store = self.store();
                let samples = store.ups_history_window(from, to, max.clamp(10, 5000) as usize, HISTORY_LEAD)?;
                let stats = store.ups_stats_between(from, to)?;
                Response::UpsHistory { samples, stats }
            }
            Request::ResetSnmpState => {
                if let Some(s) = self.snmp() {
                    s.reset_replay();
                }
                info!("snmp: v3 sender state reset");
                Response::Ok
            }
            Request::ResetUpsCalibration => {
                if let Some(u) = self.ups() {
                    u.reset_calibration();
                }
                info!("ups: runtime calibration reset");
                Response::Ok
            }
            Request::CancelShutdown => {
                if let Some(u) = self.ups() {
                    u.cancel_shutdown();
                }
                info!("ups: cancel requested");
                Response::Ok
            }
            Request::SetUpsPassword(p) => {
                self.set_secret(crate::ups::SECRET_PASSWORD, p.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                self.fresh.lock().unwrap_or_else(|p| p.into_inner())[1] = t;
                if let Some(u) = self.ups() {
                    u.nudge();
                }
                info!("ups password {}", if p.is_some() { "set" } else { "cleared" });
                Response::Ok
            }
            Request::ForwardStatus => {
                let channels = self.config.read().await.forward.channels.clone();
                Response::Forward(crate::forward::read_status(self, &channels))
            }
            Request::TestChannel(id) => match crate::forward::test(self, &id).await {
                Ok(()) => Response::Ok,
                Err(e) => Response::error(ErrorCode::BadRequest, e),
            },
            Request::TestChannelDraft { channel, secret } => {
                match crate::forward::test_draft(self, &channel, secret).await {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::error(ErrorCode::BadRequest, e),
                }
            }
            Request::RetryDeliveries(channel) => {
                let n = self.store().retry_failed_deliveries(channel.as_deref(), t)?;
                info!("forward: {n} failed deliveries queued again");
                if let Some(f) = self.forward() {
                    f.nudge();
                }
                Response::Ok
            }
            Request::SetChannelSecret { channel, secret } => {
                if channel.is_empty()
                    || !channel
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                {
                    return Ok(Response::error(ErrorCode::BadRequest, "bad channel id"));
                }
                if secret
                    .as_deref()
                    .is_some_and(|s| s.contains(['\r', '\n']) || s.len() > 2048)
                {
                    return Ok(Response::error(ErrorCode::BadRequest, "invalid secret"));
                }
                let name = nlm_core::forward::secret_name(&channel);
                self.set_secret(&name, secret.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                info!("{name} {}", if secret.is_some() { "set" } else { "cleared" });
                if let Some(f) = self.forward() {
                    f.nudge();
                }
                Response::Ok
            }
            Request::WebhookStatus => Response::Webhook(self.webhook().map(|s| s.status()).unwrap_or_default()),
            Request::Certificate => Response::Certificate(crate::smtp::certificate_info(self)),
            Request::RenewCertificate => match crate::smtp::renew_certificate(self).await {
                Ok(info) => {
                    // The receivers rebind with the new certificate right away.
                    if let Some(s) = self.smtp() {
                        s.nudge();
                    }
                    if let Some(s) = self.syslog() {
                        s.nudge();
                    }
                    if let Some(s) = self.webhook() {
                        s.nudge();
                    }
                    Response::Certificate(Some(info))
                }
                Err(e) => Response::error(ErrorCode::Internal, e),
            },
            Request::NtpStatus => Response::Ntp(self.ntp().map(|s| s.status()).unwrap_or_default()),
            Request::SnmpStatus => Response::Snmp(self.snmp().map(|s| s.status()).unwrap_or_default()),
            Request::SyslogStatus => Response::Syslog(self.syslog().map(|s| s.status()).unwrap_or_default()),
            Request::SmtpStatus => Response::Smtp(self.smtp().map(|s| s.status()).unwrap_or_default()),
            Request::DhcpStatus => Response::Dhcp(self.dhcp().map(|d| d.status()).unwrap_or_default()),
            Request::NetworkJournal => Response::Journal(crate::netmode::NetMode::new(&self.data_dir).journal()),
            Request::NetworkReport => match tokio::task::spawn_blocking(nlm_netcfg::probe).await {
                Ok(r) => Response::NetReport(r),
                Err(e) => Response::error(ErrorCode::Internal, format!("probe: {e}")),
            },
            r @ (Request::ApplyNetwork | Request::RevertNetwork) => {
                let _guard = self.net_lock.lock().await;
                let revert = matches!(r, Request::RevertNetwork);
                if revert {
                    let _w = self.config_write.lock().await;
                    let mut cfg = self.config.read().await.clone();
                    cfg.network.mode = nlm_core::config::NetworkMode::Off;
                    save_config(&self.config_path, &cfg)?;
                    *self.config.write().await = cfg;
                }
                let (net, listeners) = {
                    let c = self.config.read().await;
                    (c.network.clone(), nlm_core::netplan::listeners(&c))
                };
                let dir = self.data_dir.clone();
                let cfg = net.clone();
                // COM / WMI calls block: off the async workers.
                let r = tokio::task::spawn_blocking(move || {
                    let ch = crate::netmode::SystemChanger {
                        program: std::env::current_exe().unwrap_or_default(),
                    };
                    let nm = crate::netmode::NetMode::new(&dir);
                    if revert {
                        nm.revert(&ch)
                    } else {
                        nm.apply(&cfg, listeners, &ch)
                    }
                })
                .await;
                // The DHCP server re-evaluates the adapter right away.
                if let Some(d) = self.dhcp() {
                    d.recheck(net.clone());
                }
                // The adapter was bounced (new address): a NAS that missed the link change
                // keeps its old lease until a renewal minutes later. If no DHCP request from a
                // fixed device arrives soon, bounce once more.
                let bounced = matches!(&r, Ok(Ok(done)) if done.iter().any(|d| d.starts_with('↻')));
                if bounced && !revert && !net.dhcp.reservations.is_empty() {
                    if let Some(d) = self.dhcp() {
                        tokio::spawn(nudge_nas(d, net.clone()));
                    }
                }
                match r {
                    Ok(Ok(done)) => {
                        info!(
                            "network {}: {} step(s)",
                            if revert { "revert" } else { "apply" },
                            done.len()
                        );
                        Response::NetworkChanges(done)
                    }
                    Ok(Err(e)) => {
                        warn!("network change failed: {e}");
                        Response::error(ErrorCode::Internal, e)
                    }
                    Err(e) => Response::error(ErrorCode::Internal, format!("network task: {e}")),
                }
            }
            Request::SetRetention(policy) => {
                let _w = self.config_write.lock().await;
                let mut cfg = self.config.read().await.clone();
                cfg.retention = policy.sanitized();
                save_config(&self.config_path, &cfg)?;
                *self.config.write().await = cfg;
                info!("retention policy updated");
                Response::Ok
            }
            Request::Inject(n) => {
                let outcome = self
                    .ingest(NewNotification {
                        source: Source::System,
                        origin: "local".into(),
                        severity: n.severity,
                        title: n.title,
                        body: n.body,
                        tags: vec!["test".into()],
                        raw: None,
                        dedupe_key: None,
                        received_at: t,
                    })
                    .await?;
                Response::Affected(outcome.id() as u64)
            }
            // Handled by the transport (it owns the connection); answering here keeps the
            // dispatcher total.
            Request::Subscribe => Response::Ok,
        })
    }

    fn mutate(&self, f: impl FnOnce(&Store) -> nlm_store::Result<u64>) -> Result<Response, AppError> {
        let store = self.store();
        let n = f(&store)?;
        self.announce_counts(&store);
        Ok(Response::Affected(n))
    }
}

fn load_config(path: &Path) -> Result<AppConfig, AppError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AppConfig::default()),
        Err(e) => Err(e.into()),
    }
}

fn save_config(path: &Path, cfg: &AppConfig) -> Result<(), AppError> {
    // A name of its own per save: two saves never write the same temporary file.
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(cfg)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// After a subnet change: waits for a fixed device to take an address in the new subnet; if
/// none did within 45 s, restarts the adapter once more.
async fn nudge_nas(d: DhcpHandle, net: nlm_core::config::NetworkConfig) {
    let macs: Vec<String> = net
        .dhcp
        .reservations
        .iter()
        .map(|r| r.mac.to_ascii_lowercase())
        .collect();
    let since = now() as u64;
    let prefix = net.prefix_len.min(32);
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
    let same = |ip: std::net::Ipv4Addr| (u32::from(ip) & mask) == (u32::from(net.host_address) & mask);
    let renewed = |st: &nlm_core::net::DhcpStatus| {
        st.leases.iter().any(|l| {
            macs.contains(&l.mac.to_ascii_lowercase())
                && same(l.ip)
                && l.expires_at > since + net.dhcp.lease_secs as u64 / 2
        })
    };
    for _ in 0..45 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if renewed(&d.status()) {
            return;
        }
    }
    let Some(id) = net.interface_id.clone() else { return };
    warn!("network: no DHCP request from the NAS after the change; restarting the adapter once more");
    let _ = tokio::task::spawn_blocking(move || {
        use crate::netmode::NetChanger;
        let ch = crate::netmode::SystemChanger {
            program: std::env::current_exe().unwrap_or_default(),
        };
        let idx = ch
            .report()
            .adapters
            .ok()
            .and_then(|l| l.into_iter().find(|a| a.guid.eq_ignore_ascii_case(&id)))
            .map(|a| a.if_index);
        if let Some(i) = idx {
            if let Err(e) = ch.restart_adapter(i) {
                warn!("network: restarting adapter {i}: {e}");
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::notification::{Query, Severity};
    use nlm_ipc::TestNotification;

    async fn app() -> (PathBuf, Arc<App>) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("nlm-app-{}-{}-{n}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        (dir, app)
    }

    /// F1: stored passwords never go to an address chosen by an unelevated caller.
    #[tokio::test]
    async fn stored_secrets_stay_with_the_configured_device() {
        let (_dir, app) = app().await;
        let mut cfg = app.config().await;
        cfg.nas.url = "https://192.168.137.92".into();
        cfg.nas.verify_tls = true;
        cfg.ups.host = "192.168.137.92".into();
        app.handle(Request::SetConfig(cfg), true).await;
        // Typing the password means typing the account too (the name is as sensitive).
        let nas = |url: &str, verify_tls, password: Option<&str>| Request::NasTest {
            url: url.into(),
            username: password.map(|_| "admin".to_string()),
            password: password.map(str::to_string),
            verify_tls,
        };
        let forbidden = |r: Response| {
            matches!(
                r,
                Response::Error {
                    code: ErrorCode::Forbidden,
                    ..
                }
            )
        };
        assert!(forbidden(
            app.handle(nas("http://evil.example", false, None), false).await
        ));
        // Same address but without certificate checks (a man in the middle could read it).
        assert!(forbidden(
            app.handle(nas("https://192.168.137.92", false, None), false).await
        ));
        assert!(!forbidden(
            app.handle(nas("https://192.168.137.92/", true, None), false).await
        ));
        // Typed credentials may go to another device; administrators may test anything.
        assert_eq!(
            app.stored_secret_elsewhere(&nas("http://10.0.0.9", false, Some("x")))
                .await,
            None
        );
        assert!(!forbidden(
            app.handle(nas("http://127.0.0.1:9", false, None), true).await
        ));
        // But never this PC itself for an unelevated caller (the service runs as SYSTEM).
        assert!(forbidden(
            app.handle(nas("http://127.0.0.1:9", false, Some("x")), false).await
        ));
        let ups = |host: &str, password: Option<&str>| Request::UpsTest {
            host: host.into(),
            port: 3493,
            ups: "qnapups".into(),
            username: "admin".into(),
            password: password.map(str::to_string),
        };
        assert!(forbidden(app.handle(ups("10.0.0.5", None), false).await));
        assert!(forbidden(app.handle(ups("127.0.0.1", Some("x")), false).await));
        assert!(!forbidden(app.handle(ups("127.0.0.1", Some("x")), true).await));
    }

    /// F1b: NAS / UPS credentials belong to their address.
    #[tokio::test]
    async fn credentials_are_bound_to_their_address() {
        let (dir, app) = app().await;
        let mut cfg = app.config().await;
        cfg.nas.url = "https://192.168.137.92".into();
        cfg.ups.host = "192.168.137.92".into();
        app.handle(Request::SetNasUsername(Some("admin".into())), true).await;
        app.handle(Request::SetNasPassword(Some("pw".into())), true).await;
        app.handle(Request::SetUpsPassword(Some("123456".into())), true).await;
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_some());
        // Another save, same addresses: kept.
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(app.secret(crate::nas::SECRET_USERNAME).is_some());
        // New NAS address without entering the account again: the account is gone, the UPS
        // password (address unchanged) stays.
        cfg.nas.url = "https://10.0.0.9".into();
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(app.secret(crate::nas::SECRET_USERNAME).is_none());
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_none());
        assert!(app.secret(crate::ups::SECRET_PASSWORD).is_some());
        // Entered again together with the new address: kept.
        app.handle(Request::SetNasUsername(Some("admin".into())), true).await;
        app.handle(Request::SetNasPassword(Some("pw2".into())), true).await;
        cfg.nas.url = "https://10.0.0.10".into();
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_some());
        // The configuration file edited by hand: the next start deletes the UPS password.
        drop(app);
        let mut edited = load_config(&paths::config_path(&dir)).unwrap();
        edited.ups.host = "10.6.6.6".into();
        save_config(&paths::config_path(&dir), &edited).unwrap();
        let key = crate::keyfile::load_or_create(&paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        assert!(app.secret(crate::ups::SECRET_PASSWORD).is_none());
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_some());
        // Certificate checks turned off, account not entered again: deleted as well.
        let mut cfg = app.config().await;
        cfg.nas.verify_tls = true;
        app.handle(Request::SetNasUsername(Some("admin".into())), true).await;
        app.handle(Request::SetNasPassword(Some("pw3".into())), true).await;
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_some());
        cfg.nas.verify_tls = false;
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_none());
        assert!(app.secret(crate::nas::SECRET_USERNAME).is_none());
        // Turned back on (safer): the account entered with it off stays.
        app.handle(Request::SetNasUsername(Some("admin".into())), true).await;
        app.handle(Request::SetNasPassword(Some("pw4".into())), true).await;
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        cfg.nas.verify_tls = true;
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_some());
        // Plain http: the certificate setting does not matter either way.
        cfg.nas.url = "http://10.0.0.10:8080".into();
        app.handle(Request::SetNasUsername(Some("admin".into())), true).await;
        app.handle(Request::SetNasPassword(Some("pw5".into())), true).await;
        app.handle(Request::SetConfig(cfg.clone()), true).await;
        cfg.nas.verify_tls = false;
        app.handle(Request::SetConfig(cfg), true).await;
        assert!(app.secret(crate::nas::SECRET_PASSWORD).is_some());
    }

    /// L2: a non-administrator cannot make the service contact others without limit.
    #[tokio::test]
    async fn outbound_tests_are_rate_limited() {
        let (_dir, app) = app().await;
        let limited = |r: &Response| matches!(r, Response::Error { message, .. } if message.starts_with("too many"));
        for _ in 0..OUTBOUND_PER_MINUTE {
            assert!(!limited(&app.handle(Request::TestChannel("nope".into()), false).await));
        }
        assert!(limited(&app.handle(Request::TestChannel("nope".into()), false).await));
        // Administrators are not limited.
        assert!(!limited(&app.handle(Request::TestChannel("nope".into()), true).await));
    }

    /// A draft channel test uses the stored secret only for the saved destination.
    #[tokio::test]
    async fn draft_channel_tests_keep_stored_secrets() {
        let (_dir, app) = app().await;
        let ch = nlm_core::forward::Channel {
            id: "tg".into(),
            name: "tg".into(),
            enabled: true,
            kind: nlm_core::forward::ChannelKind::Telegram {
                chat_id: "12345".into(),
            },
        };
        let r = app
            .handle(
                Request::TestChannelDraft {
                    channel: ch,
                    secret: None,
                },
                false,
            )
            .await;
        assert!(
            matches!(&r, Response::Error { message, .. } if message.contains("type the password")),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn ups_command_grants() {
        let (_dir, app) = app().await;
        // A process that exists (on Windows its start time is checked): this test itself.
        let pid = std::process::id();
        let started = process_started(pid).expect("own process");
        // Only an administrator may grant.
        assert!(matches!(
            app.handle(Request::GrantUpsCommands { pid }, false).await,
            Response::Error {
                code: ErrorCode::Forbidden,
                ..
            }
        ));
        assert!(!app.granted(pid, started));
        assert!(matches!(
            app.handle(Request::GrantUpsCommands { pid }, true).await,
            Response::Ok
        ));
        assert!(app.granted(pid, started));
        // Another process, or the same id started at another time, is not granted.
        assert!(!app.granted(pid.wrapping_add(4), started));
        assert!(!app.granted(pid, started + 7));
        // Only instant commands are covered.
        assert!(Request::UpsRun("beeper.mute".into()).grantable());
        assert!(Request::UpsRun("test.battery.start.quick".into()).grantable());
        for c in [
            "load.off",
            "load.off.delay",
            "shutdown.return",
            "shutdown.stayoff",
            "test.failure.start",
            "test.battery.start.deep",
            "calibrate.start",
            "bypass.start",
        ] {
            assert!(!Request::UpsRun(c.into()).grantable(), "{c}");
        }
        assert!(Request::UpsRun("shutdown.stop".into()).grantable());
        assert!(!Request::SetConfig(Default::default()).grantable());
        assert!(!Request::GrantUpsCommands { pid: 1 }.grantable());
        // Unused for 15 minutes: gone.
        app.grants.lock().unwrap().get_mut(&pid).unwrap().1 = now() - 1;
        assert!(!app.granted(pid, started));
    }

    #[tokio::test]
    async fn admin_gate_and_flow() {
        let (dir, app) = app().await;
        let mut events = app.subscribe();
        let inject = Request::Inject(TestNotification {
            title: "hello".into(),
            body: "b".into(),
            severity: Severity::Warning,
        });
        assert!(matches!(
            app.handle(inject.clone(), false).await,
            Response::Error {
                code: ErrorCode::Forbidden,
                ..
            }
        ));
        let Response::Affected(id) = app.handle(inject, true).await else {
            panic!()
        };
        assert!(matches!(events.recv().await.unwrap(), Event::Notification(n) if n.title == "hello"));

        let Response::Notifications(list) = app.handle(Request::List(Query::default()), false).await else {
            panic!()
        };
        assert_eq!(list.len(), 1);
        assert!(matches!(
            app.handle(
                Request::SetRead {
                    ids: vec![id as i64],
                    read: true
                },
                false
            )
            .await,
            Response::Affected(1)
        ));
        let Response::Counts(c) = app.handle(Request::Counts, false).await else {
            panic!()
        };
        assert_eq!((c.inbox, c.unread), (1, 0));

        let mut cfg = app.config().await;
        cfg.retention.archive_read_after_days = Some(1);
        assert!(matches!(
            app.handle(Request::SetConfig(cfg.clone()), false).await,
            Response::Error { .. }
        ));
        // Unusable DHCP settings are refused in the managed modes.
        let mut bad = cfg.clone();
        bad.network.mode = nlm_core::config::NetworkMode::ManagedOnly;
        bad.network.dhcp.range_end = std::net::Ipv4Addr::new(10, 0, 0, 1);
        assert!(matches!(
            app.handle(Request::SetConfig(bad), true).await,
            Response::Error { .. }
        ));
        assert!(matches!(app.handle(Request::SetConfig(cfg), true).await, Response::Ok));
        drop(app);
        let key = crate::keyfile::load_or_create(&paths::key_path(&dir)).unwrap();
        let again = App::open(&dir, &key).await.unwrap();
        assert_eq!(again.config().await.retention.archive_read_after_days, Some(1));
        drop(again);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn retention_without_admin_is_sanitized_and_kept() {
        let (dir, app) = app().await;
        let policy = nlm_core::config::RetentionPolicy {
            archive_read_after_days: Some(0),
            delete_archived_after_days: None,
            max_notifications: Some(2_000),
        };
        assert!(matches!(
            app.handle(Request::SetRetention(policy), false).await,
            Response::Ok
        ));
        let r = app.config().await.retention;
        assert_eq!(r.archive_read_after_days, Some(1));
        assert_eq!(r.delete_archived_after_days, None);
        assert_eq!(r.max_notifications, Some(2_000));
        drop(app);
        let key = crate::keyfile::load_or_create(&paths::key_path(&dir)).unwrap();
        let again = App::open(&dir, &key).await.unwrap();
        assert_eq!(again.config().await.retention, r);
        drop(again);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pipe server spawns one task per client, so request handling must be `Send`.
    #[tokio::test(flavor = "multi_thread")]
    async fn handling_is_send() {
        let (dir, app) = app().await;
        let a = app.clone();
        let r = tokio::spawn(async move { a.handle(Request::Counts, false).await })
            .await
            .unwrap();
        assert!(matches!(r, Response::Counts(_)));
        drop(app);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn protocol_mismatch() {
        let (dir, app) = app().await;
        let r = app
            .handle(
                Request::Hello {
                    client: "t".into(),
                    protocol: 999,
                },
                false,
            )
            .await;
        assert!(matches!(
            r,
            Response::Error {
                code: ErrorCode::Incompatible,
                ..
            }
        ));
        drop(app);
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }
}
