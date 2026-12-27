//! Service state and request handling, independent of the transport.

use crate::dhcp::DhcpHandle;
use crate::smtp::SmtpHandle;
use crate::{now, paths};
use log::{error, info, warn};
use nlm_core::config::AppConfig;
use nlm_core::forward::secret_name;
use nlm_core::notification::{NewNotification, Source};
use nlm_ipc::{
    DeviceCredentials, ErrorCode, Event, Request, Response, SecretChange, ServiceStatus, SnmpPasswords,
    PROTOCOL_VERSION,
};
use nlm_store::{InsertOutcome, Store, StoreError, StoreKey};
use std::collections::BTreeMap;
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
    Store(#[from] StoreError),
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
    /// When the NAS / UPS credentials were last set, not cleared (for [`FRESH_SECS`]).
    fresh: Mutex<[i64; 2]>,
    /// The NAS / UPS credentials a failed write left in doubt: treated as not stored
    /// ([`App::store_credentials`]). A restart decides by their binding.
    withheld: Mutex<[bool; 2]>,
    /// Processes allowed to run UPS instant commands unelevated: pid → (start time, expiry).
    grants: Mutex<std::collections::HashMap<u32, (u64, i64)>>,
    /// Tests: runs once in [`App::with_store`], after the settings were read.
    #[cfg(test)]
    between: Mutex<Option<Box<dyn FnOnce() + Send>>>,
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
/// address changes without them being entered again, they are deleted.
/// (secret holding the binding, secrets bound).
const BINDINGS: [(&str, &[&str]); 2] = [
    ("bind.nas", &[crate::nas::SECRET_USERNAME, crate::nas::SECRET_PASSWORD]),
    ("bind.ups", &[crate::ups::SECRET_PASSWORD]),
];
/// Credentials set this long before a configuration save belong to that save: for
/// those set by a request of their own (the nlm-cli commands). `SetConfigWithCredentials`
/// does not depend on it.
const FRESH_SECS: i64 = 120;

/// The adjusted settings already reported, while the configuration file still has the old ones
/// ([`App::keep_adjusted`]).
const STATE_ADJUSTED: &str = "state.ups.adjusted";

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
        _ => crate::ups::server_of(&cfg.ups),
    }
}

/// A secret, where an unreadable one must not be taken for a missing one.
pub(crate) fn read_secret(store: &Store, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
    #[cfg(test)]
    if store.get_secret(TEST_UNREADABLE)?.as_deref() == Some(name.as_bytes()) {
        return Err(StoreError::Decrypt);
    }
    store.get_secret(name)
}

/// Tests put the name of a secret here that then cannot be read.
#[cfg(test)]
pub(crate) const TEST_UNREADABLE: &str = "test.unreadable";

/// A configuration file cannot be replaced while a file with this extension is next to it.
#[cfg(test)]
const TEST_UNWRITABLE: &str = "unwritable";

/// Tests put the name of a binding here that then cannot be written.
#[cfg(test)]
const TEST_BINDING_UNWRITABLE: &str = "test.binding.unwritable";

/// Tests put a number here: so many more writes of credentials and bindings work, then all
/// fail, or, with "!" after it, only the next one.
#[cfg(test)]
const TEST_WRITES_LEFT: &str = "test.writes.left";

/// Called before each write.
#[cfg(test)]
fn test_write(store: &Store) -> Result<(), StoreError> {
    let Some(v) = store.get_secret(TEST_WRITES_LEFT)? else {
        return Ok(());
    };
    let v = String::from_utf8(v).unwrap();
    let (left, once) = v.strip_suffix('!').map_or((v.as_str(), ""), |n| (n, "!"));
    match (left.parse::<u32>().unwrap(), once) {
        (0, "") => {}
        (0, _) => store.delete_secret(TEST_WRITES_LEFT)?,
        (n, _) => return store.put_secret(TEST_WRITES_LEFT, format!("{}{once}", n - 1).as_bytes()),
    }
    Err(StoreError::Corrupt("test: not writable"))
}

fn put(store: &Store, name: &str, value: &[u8]) -> Result<(), StoreError> {
    #[cfg(test)]
    test_write(store)?;
    store.put_secret(name, value)
}

fn delete(store: &Store, name: &str) -> Result<(), StoreError> {
    #[cfg(test)]
    test_write(store)?;
    store.delete_secret(name)
}

/// What [`enforce_bindings`] did about a binding, other than leaving it or recording it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The address is another one: the credentials are deleted.
    AddressChanged,
    /// Nothing tells which address they were for: the credentials are deleted.
    BindingUnreadable,
    /// The binding could not be read and was written again.
    Rewritten,
    /// The binding could not be read, nor written again. Nothing is lost for now.
    RewriteFailed,
}

impl Outcome {
    /// For the log. Fixed text: never anything of the credentials or the address.
    fn text(self) -> &'static str {
        match self {
            Self::AddressChanged => "the address changed: stored credentials deleted, enter them again",
            Self::BindingUnreadable => {
                "the address they were entered for could not be read: stored credentials deleted, enter them again"
            }
            Self::Rewritten => "could not be read: written again for the same address",
            Self::RewriteFailed => "could not be read, nor written again: credentials kept until the next start",
        }
    }
}

/// Records that the credentials of `bind` are for `target`.
fn write_binding(store: &Store, bind: &str, target: &str) -> Result<(), StoreError> {
    #[cfg(test)]
    {
        if store.get_secret(TEST_BINDING_UNWRITABLE)?.as_deref() == Some(bind.as_bytes()) {
            return Err(StoreError::Corrupt("test: not writable"));
        }
        // Written anew, it can be read again.
        if store.get_secret(TEST_UNREADABLE)?.as_deref() == Some(bind.as_bytes()) {
            store.delete_secret(TEST_UNREADABLE)?;
        }
    }
    put(store, bind, target.as_bytes())
}

/// Deletes the credentials of every binding whose address is no longer `cfg`'s; records the
/// address for fresh ones and for credentials stored before bindings existed. Returns the
/// deletions and what became of a binding that could not be read and whose address is the
/// same, as logged; a binding recorded or moved otherwise is not in it (fresh credentials,
/// certificate checks turned on).
///
/// What cannot be read counts as present, and never keeps the settings from being saved or the
/// service from starting. An unreadable binding is taken from `in_effect`, the configuration
/// before the change, and written again when the address is still that one. At the start there
/// is none: the file may have been edited, so it counts as bound to no address, and those
/// credentials are deleted rather than sent to an address they may not belong to. Only where
/// the configuration has no NAS address either does that match: the account is kept, bound to
/// no address, and is deleted when one is set without entering it again.
fn enforce_bindings(
    store: &Store,
    cfg: &AppConfig,
    in_effect: Option<&AppConfig>,
    fresh: &[bool; 2],
) -> Result<Vec<(&'static str, Outcome)>, AppError> {
    let mut did = Vec::new();
    for (i, fresh) in fresh.iter().enumerate() {
        did.extend(enforce_binding(store, cfg, in_effect, *fresh, i)?.map(|o| (BINDINGS[i].0, o)));
    }
    Ok(did)
}

/// Credentials of binding `i` that were withheld (`cfg` is in effect): kept when their binding
/// can be read and names the address, else deleted.
fn settle(store: &Store, cfg: &AppConfig, withheld: bool, i: usize) -> Result<(), StoreError> {
    if withheld {
        enforce_binding(store, cfg, None, false, i)?;
    }
    Ok(())
}

/// [`enforce_bindings`] for binding `i`.
fn enforce_binding(
    store: &Store,
    cfg: &AppConfig,
    in_effect: Option<&AppConfig>,
    fresh: bool,
    i: usize,
) -> Result<Option<Outcome>, StoreError> {
    let (bind, secrets) = BINDINGS[i];
    let mut did = None;
    let target = bind_target(i, cfg);
    let (bound, unreadable) = match read_secret(store, bind) {
        Ok(b) => (b.map(|b| String::from_utf8_lossy(&b).into_owned()), false),
        Err(e) => {
            warn!("{bind}: could not be read: {e}");
            // Unknown: matches no address.
            (Some(in_effect.map_or_else(String::new, |c| bind_target(i, c))), true)
        }
    };
    let mut note = |o: Outcome| {
        warn!("{bind}: {}", o.text());
        did = Some(o);
    };
    // An unreadable one is not a missing one: with its binding gone, it would be bound to
    // the next address.
    let has = secrets.iter().any(|s| !matches!(read_secret(store, s), Ok(None)));
    if !has {
        delete(store, bind)?;
        return Ok(None);
    }
    match bound {
        // Left unreadable, the next start would delete the credentials. Failing to write
        // it loses nothing now, and must not fail a save that is already in the file.
        Some(b) if b == target && unreadable => match write_binding(store, bind, &target) {
            Ok(()) => note(Outcome::Rewritten),
            Err(e) => {
                warn!("{bind}: could not be written: {e}");
                note(Outcome::RewriteFailed);
            }
        },
        Some(b) if b == target => {}
        // Certificate checks turned on (safer), or the setting is moot (http): kept.
        Some(b) if b.strip_suffix(" (unverified)") == Some(target.as_str()) => write_binding(store, bind, &target)?,
        Some(_) if !fresh => {
            for s in secrets {
                delete(store, s)?;
            }
            delete(store, bind)?;
            note(match (unreadable, in_effect) {
                (true, None) => Outcome::BindingUnreadable,
                _ => Outcome::AddressChanged,
            });
        }
        _ => write_binding(store, bind, &target)?,
    }
    Ok(did)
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

/// A channel secret taken out by [`App::withdraw_channel_secrets`].
struct Withdrawn<'a> {
    channel: &'a str,
    /// An error: it could not be read, so it cannot be put back either.
    secret: Result<Option<Vec<u8>>, StoreError>,
    /// The channel was waiting for its secret before.
    waiting: bool,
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
        // Before anything uses them: numbers outside their limits would keep the UPS from being
        // monitored.
        let adjusted = config.ups.shutdown.adjust();
        // The configuration file may have been edited: credentials stay with their address.
        enforce_bindings(&store, &config, None, &[false; 2])?;
        crate::guard::set_config(config.guard);
        let (events, _) = broadcast::channel(256);
        let app = Arc::new(Self {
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
            withheld: Mutex::new([false; 2]),
            guard: Mutex::new(None),
            busy: Mutex::new(std::collections::HashSet::new()),
            outbound_rate: Mutex::new(nlm_core::guard::RateLimiter::new(60_000, OUTBOUND_PER_MINUTE, 16)),
            config_write: tokio::sync::Mutex::new(()),
            grants: Mutex::new(std::collections::HashMap::new()),
            #[cfg(test)]
            between: Mutex::new(None),
        });
        app.keep_adjusted(&adjusted).await;
        Ok(app)
    }

    /// Reports the numbers of the automatic shutdown that were adjusted at this start, then
    /// writes them to the configuration file. In this order, so that an interruption never
    /// leaves them changed without a word. What was reported is remembered until the file is
    /// written: when that fails, the next start tries again without another notification.
    /// Nothing here keeps the service from starting.
    async fn keep_adjusted(&self, adjusted: &[nlm_core::ups::Adjusted]) {
        let forget = || {
            if let Err(e) = self.set_secret(STATE_ADJUSTED, None) {
                warn!("ups: {STATE_ADJUSTED}: {e}");
            }
        };
        if adjusted.is_empty() {
            return forget();
        }
        warn!("ups: automatic shutdown settings outside their limits, adjusted: {adjusted:?}");
        let text = crate::ups::adjusted_text(adjusted);
        if self.secret(STATE_ADJUSTED).as_deref() != Some(text.as_bytes()) {
            let n = NewNotification {
                source: Source::System,
                origin: "NasLanManager".into(),
                severity: nlm_core::notification::Severity::Warning,
                title: "UPS 自動關機的設定值已調整".into(),
                body: text.clone(),
                tags: vec!["ups".into()],
                raw: None,
                dedupe_key: Some(format!("ups:adjusted:{adjusted:?}")),
                received_at: now(),
            };
            if let Err(e) = self.ingest(n.clamp()).await {
                warn!("ups: the adjusted settings could not be reported, trying again at the next start: {e}");
                return;
            }
            if let Err(e) = self.set_secret(STATE_ADJUSTED, Some(text.as_bytes())) {
                warn!("ups: {STATE_ADJUSTED}: {e}");
            }
        }
        match save_config(&self.config_path, &self.config().await) {
            Ok(()) => forget(),
            Err(e) => warn!("ups: the adjusted settings are used but not stored, trying again at the next start: {e}"),
        }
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

    /// Reads settings and secrets that belong together. A change of the settings keeps the
    /// lock taken here until its credentials are stored and it is in effect, so what `read`
    /// sees is of one configuration. Lock order: the configuration, then the database.
    pub(crate) async fn with_store<T>(&self, read: impl FnOnce(&AppConfig, &Store) -> T) -> T {
        let cfg = self.config.read().await;
        #[cfg(test)]
        {
            let hook = self.between.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        read(&cfg, &self.store())
    }

    /// The NAS settings with the account (user name, password; empty: not stored) for them.
    pub(crate) async fn nas_access(&self) -> (nlm_core::nas::NasConfig, String, String) {
        self.with_store(|cfg, store| self.stored_nas(cfg, store)).await
    }

    fn stored_nas(&self, cfg: &AppConfig, store: &Store) -> (nlm_core::nas::NasConfig, String, String) {
        let withheld = self.withheld(0);
        let text = |name| match store.get_secret(name) {
            Ok(Some(v)) if !withheld => String::from_utf8_lossy(&v).into_owned(),
            _ => String::new(),
        };
        (
            cfg.nas.clone(),
            text(crate::nas::SECRET_USERNAME),
            text(crate::nas::SECRET_PASSWORD),
        )
    }

    /// The UPS settings with the NUT password (empty: not stored) for them.
    pub(crate) async fn ups_access(&self) -> (nlm_core::ups::UpsConfig, Result<String, String>) {
        self.with_store(|cfg, store| (cfg.ups.clone(), self.stored_ups_password(store)))
            .await
    }

    pub(crate) fn stored_ups_password(&self, store: &Store) -> Result<String, String> {
        match self.withheld(1) {
            true => Ok(String::new()),
            false => crate::ups::stored_password(store),
        }
    }

    /// Before credentials of binding `i` are stored on their own: binds them to the address in
    /// effect when they have no binding yet, also when there is no address. Otherwise an
    /// address set later would take them for its own. A save within [`FRESH_SECS`] still moves
    /// them to its address.
    ///
    /// Under `config_write`, so the address is the one in effect when they are stored.
    async fn bind_to_current(&self, i: usize) -> Result<(), StoreError> {
        let cfg = self.config.read().await;
        let store = self.store();
        let bind = BINDINGS[i].0;
        match read_secret(&store, bind) {
            Ok(None) => write_binding(&store, bind, &bind_target(i, &cfg)),
            // Bound already, or unreadable: the next save or start decides.
            _ => Ok(()),
        }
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

    /// Hands the UPS settings to the poller. Under `config_write` like every change of them,
    /// so they are never older than what it has.
    pub(crate) async fn publish_ups(&self, u: &crate::ups::UpsHandle) {
        let _w = self.config_write.lock().await;
        let password = crate::ups::password(self);
        u.publish(&self.config.read().await.ups, password);
        u.nudge();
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
            body_cut: false,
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
    /// with a server of their own).
    fn stored_secret_elsewhere(cfg: &AppConfig, req: &Request) -> Option<&'static str> {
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

    /// A request of a non-administrator, with the stored credentials it asks for filled in:
    /// read together with the address they may go to, so a change of both in between cannot
    /// send the new ones to the old address.
    async fn with_stored_secrets(&self, mut req: Request) -> Result<Request, (ErrorCode, String)> {
        self.with_store(|cfg, store| {
            if let Some(why) = Self::stored_secret_elsewhere(cfg, &req) {
                return Err((ErrorCode::Forbidden, why.into()));
            }
            match &mut req {
                Request::NasTest { username, password, .. } => {
                    let (_, u, p) = self.stored_nas(cfg, store);
                    username.get_or_insert(u);
                    password.get_or_insert(p);
                }
                Request::UpsTest {
                    password: password @ None,
                    ..
                } => match self.stored_ups_password(store) {
                    Ok(p) => *password = Some(p),
                    Err(e) => return Err((ErrorCode::Internal, e)),
                },
                _ => {}
            }
            Ok(req)
        })
        .await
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
    pub async fn handle(&self, mut req: Request, elevated: bool) -> Response {
        if req.requires_admin() && !elevated {
            return Response::error(
                ErrorCode::Forbidden,
                "this request needs an administrator (elevated) client",
            );
        }
        if !elevated {
            // Only these: cancelling a shutdown, for one, must not wait for the settings or the
            // database.
            if matches!(req, Request::NasTest { .. } | Request::UpsTest { .. }) {
                req = match self.with_stored_secrets(req).await {
                    Ok(r) => r,
                    Err((code, why)) => return Response::error(code, why),
                };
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
            Request::List(q) => {
                let mut list = self.store().list_notifications(&q)?;
                nlm_ipc::fit_list(&mut list);
                Response::Notifications(list)
            }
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
            Request::SetConfig(cfg) => self.apply_config(cfg, DeviceCredentials::default(), t).await?,
            Request::SetConfigWithCredentials { config, credentials } => {
                self.apply_config(config, credentials, t).await?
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
            Request::SetSnmpPasswords(SnmpPasswords { auth, privacy }) => {
                let short = |p: &SecretChange| matches!(p, SecretChange::Set(p) if p.chars().count() < nlm_core::usm::MIN_PASSWORD);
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
                    let value = match p {
                        SecretChange::Keep => continue,
                        SecretChange::Clear => None,
                        SecretChange::Set(p) => Some(p.as_bytes()),
                    };
                    self.set_secret(name, value).map_err(std::io::Error::other)?;
                    info!("{name} {}", if value.is_some() { "set" } else { "cleared" });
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
                let (_, stored_name, stored_password) = self.nas_access().await;
                let password = password.unwrap_or(stored_password);
                let username = username.unwrap_or(stored_name);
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
                let (cfg, user, pw) = self.nas_access().await;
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
                let _w = self.config_write.lock().await;
                self.settle(0).await?;
                if u.is_some() {
                    self.bind_to_current(0).await?;
                }
                self.set_secret(crate::nas::SECRET_USERNAME, u.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                // Clearing is not entering: what is left stays with its address.
                if u.is_some() {
                    self.fresh.lock().unwrap_or_else(|p| p.into_inner())[0] = t;
                }
                if let Some(n) = self.nas() {
                    n.nudge();
                }
                info!("nas user name {}", if u.is_some() { "set" } else { "cleared" });
                Response::Ok
            }
            Request::SetNasPassword(p) => {
                let _w = self.config_write.lock().await;
                self.settle(0).await?;
                if p.is_some() {
                    self.bind_to_current(0).await?;
                }
                self.set_secret(crate::nas::SECRET_PASSWORD, p.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                if p.is_some() {
                    self.fresh.lock().unwrap_or_else(|p| p.into_inner())[0] = t;
                }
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
                let password = match password {
                    Some(p) => p,
                    None => match crate::ups::password(self) {
                        Ok(p) => p,
                        Err(e) => return Ok(Response::error(ErrorCode::Internal, e)),
                    },
                };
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
                info!("ups: cancel requested");
                match self.ups().map(|u| u.cancel_shutdown()) {
                    Some(Err(e)) => Response::error(ErrorCode::BadRequest, e),
                    _ => Response::Ok,
                }
            }
            Request::ShutdownNow => {
                info!("ups: shutdown now requested");
                let r = match self.ups() {
                    Some(u) => u.shutdown_now().await,
                    None => Err("no shutdown countdown is running".into()),
                };
                match r {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::error(ErrorCode::BadRequest, e),
                }
            }
            Request::SetUpsPassword(p) => {
                let _w = self.config_write.lock().await;
                self.settle(1).await?;
                if p.is_some() {
                    self.bind_to_current(1).await?;
                }
                self.set_secret(crate::ups::SECRET_PASSWORD, p.as_deref().map(str::as_bytes))
                    .map_err(std::io::Error::other)?;
                if p.is_some() {
                    self.fresh.lock().unwrap_or_else(|p| p.into_inner())[1] = t;
                }
                if let Some(u) = self.ups() {
                    u.publish(&self.config.read().await.ups, Ok(p.clone().unwrap_or_default()));
                    u.nudge();
                }
                info!("ups password {}", if p.is_some() { "set" } else { "cleared" });
                Response::Ok
            }
            Request::ForwardStatus => Response::Forward(crate::forward::read_status(self).await),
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
                // Not in the middle of a change of its destination.
                let _w = self.config_write.lock().await;
                let name = secret_name(&channel);
                self.set_secret(&name, secret.as_deref().map(str::as_bytes))
                    .and_then(|()| self.set_secret(&crate::forward::waiting_name(&channel), None))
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

    /// [`Request::SetConfig`], also with credentials: checks everything, then saves the
    /// settings, stores the credentials and puts both into effect together.
    async fn apply_config(&self, cfg: AppConfig, credentials: DeviceCredentials, t: i64) -> Result<Response, AppError> {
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
        let credentials = match credentials.checked() {
            Ok(c) => c,
            Err(e) => return Ok(Response::error(ErrorCode::BadRequest, e)),
        };
        // Held until the settings are in effect: see `with_store`.
        let mut current = self.config.write().await;
        // A channel secret has no binding, so the old one must be gone before the file names
        // the new destination, and the new one must not be there before it does.
        let (withdrawn, done) = self.withdraw_channel_secrets(&credentials.channels);
        let saved = done
            .map_err(AppError::from)
            .and_then(|()| save_config(&self.config_path, &cfg));
        if let Err(e) = saved {
            // Nothing has changed.
            return match self.put_back(withdrawn) {
                Ok(()) => Err(e),
                Err(lost) => {
                    warn!("the secrets of forwarding channels could not be put back: {lost}");
                    Ok(Response::error(
                        ErrorCode::Internal,
                        format!("nothing was saved ({e}); the secrets of the forwarding channels may be lost, enter them again"),
                    ))
                }
            };
        }
        // From here on the settings are the new ones, whatever becomes of the credentials (see
        // `store_credentials`).
        crate::guard::set_config(cfg.guard);
        if let Some(d) = self.dhcp() {
            d.reconfigure(cfg.network.clone());
        }
        let stored = self.store_credentials(&current, &cfg, &credentials, t);
        let channels_stored = self.store_channel_secrets(&credentials.channels);
        // As left by it: never the old one for a new address.
        let ups_password = crate::ups::password(self);
        *current = cfg;
        // A countdown follows the new settings at once; its poll may be waiting for the
        // network.
        if let Some(u) = self.ups() {
            u.publish(&current.ups, ups_password);
        }
        drop(current);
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
        let mut lost = Vec::new();
        for (what, stored) in [
            ("the NAS / UPS credentials", stored),
            ("the secrets of the forwarding channels", channels_stored),
        ] {
            if let Err(e) = stored {
                warn!("{what} could not be stored: {e}");
                lost.push(format!(
                    "the settings were saved, but not {what}; enter them again ({e})"
                ));
            }
        }
        Ok(match lost.is_empty() {
            true => Response::Ok,
            false => Response::error(ErrorCode::Internal, lost.join("; ")),
        })
    }

    /// Before the settings are saved: deletes the channel secrets that are to be replaced or
    /// cleared, and notes that these channels wait for theirs, so that until it is stored, also
    /// after a restart, their messages stay in the queue instead of failing without it
    /// ([`crate::forward::access`]). Returns what it took out, also when it fails.
    fn withdraw_channel_secrets<'a>(
        &self,
        changes: &'a BTreeMap<String, SecretChange>,
    ) -> (Vec<Withdrawn<'a>>, Result<(), StoreError>) {
        let store = self.store();
        let mut taken = Vec::new();
        for (channel, _) in changes.iter().filter(|(_, c)| **c != SecretChange::Keep) {
            let (name, waiting) = (secret_name(channel), crate::forward::waiting_name(channel));
            taken.push(Withdrawn {
                channel,
                secret: read_secret(&store, &name),
                waiting: !matches!(store.get_secret(&waiting), Ok(None)),
            });
            if let Err(e) = put(&store, &waiting, b"1").and_then(|()| delete(&store, &name)) {
                return (taken, Err(e));
            }
        }
        (taken, Ok(()))
    }

    /// The settings were not saved: undoes [`App::withdraw_channel_secrets`]. A secret that
    /// cannot be put back leaves its channel waiting. Every channel is tried.
    fn put_back(&self, taken: Vec<Withdrawn>) -> Result<(), StoreError> {
        let store = self.store();
        let mut result = Ok(());
        for w in taken {
            let one = || {
                let name = secret_name(w.channel);
                if let Some(secret) = w.secret? {
                    // Not when it is still there: that needs no write that could fail.
                    if store.get_secret(&name)?.as_ref() != Some(&secret) {
                        put(&store, &name, &secret)?;
                    }
                }
                match w.waiting {
                    true => Ok(()),
                    false => delete(&store, &crate::forward::waiting_name(w.channel)),
                }
            };
            result = result.and(one());
        }
        result
    }

    /// After the settings were saved: stores the new channel secrets. Those that fail leave
    /// their channels waiting; every channel is tried.
    fn store_channel_secrets(&self, changes: &BTreeMap<String, SecretChange>) -> Result<(), StoreError> {
        let store = self.store();
        let mut result = Ok(());
        for (channel, change) in changes {
            let name = secret_name(channel);
            let (done, what) = match change {
                SecretChange::Keep => continue,
                SecretChange::Clear => (Ok(()), "cleared"),
                SecretChange::Set(v) => (put(&store, &name, v.as_bytes()), "set"),
            };
            let done = done.and_then(|()| delete(&store, &crate::forward::waiting_name(channel)));
            match &done {
                Ok(()) => info!("{name} {what}"),
                Err(e) => warn!("{name}: {e}"),
            }
            result = result.and(done);
        }
        result
    }

    /// Stores what `cfg` brings along, which is in the file already and replaces `current`. For
    /// each device on its own; a failure of one is returned after the other was done.
    ///
    /// There is no transaction over the file and the database. The order of the writes keeps
    /// every state between two of them safe, for the next start ([`enforce_bindings`]) as well:
    /// 1. The credentials to be replaced or cleared are deleted, while their binding still
    ///    names the old address: what is left of them is deleted when that is not `cfg`'s.
    /// 2. [`enforce_binding`]: the others are deleted, or bound to the new address.
    /// 3. The binding for the new ones, then these: none is ever stored without its binding.
    ///
    /// When a write fails, what is stored may be of either configuration: it is withheld until
    /// it can be put in order ([`settle`]).
    fn store_credentials(
        &self,
        current: &AppConfig,
        cfg: &AppConfig,
        credentials: &DeviceCredentials,
        t: i64,
    ) -> Result<(), StoreError> {
        // Not after now: the clock was set back, and how long ago is unknown.
        let fresh = std::mem::take(&mut *self.fresh.lock().unwrap_or_else(|p| p.into_inner()))
            .map(|at| (0..=FRESH_SECS).contains(&(t - at)));
        let changes: [&[(&str, &SecretChange)]; 2] = [
            &[
                (crate::nas::SECRET_USERNAME, &credentials.nas_username),
                (crate::nas::SECRET_PASSWORD, &credentials.nas_password),
            ],
            &[(crate::ups::SECRET_PASSWORD, &credentials.ups_password)],
        ];
        let store = self.store();
        let mut withheld = self.withheld.lock().unwrap_or_else(|p| p.into_inner());
        let mut result = Ok(());
        for (i, changes) in changes.into_iter().enumerate() {
            let one = || {
                settle(&store, current, withheld[i], i)?;
                for (name, _) in changes.iter().filter(|(_, c)| **c != SecretChange::Keep) {
                    delete(&store, name)?;
                }
                let entered = changes.iter().any(|(_, c)| matches!(c, SecretChange::Set(_)));
                enforce_binding(&store, cfg, Some(current), fresh[i] || entered, i)?;
                if entered {
                    write_binding(&store, BINDINGS[i].0, &bind_target(i, cfg))?;
                }
                for (name, change) in changes {
                    match change {
                        SecretChange::Set(v) => {
                            put(&store, name, v.as_bytes())?;
                            info!("{name} set");
                        }
                        SecretChange::Clear => info!("{name} cleared"),
                        SecretChange::Keep => {}
                    }
                }
                Ok(())
            };
            let done = one();
            withheld[i] = done.is_err();
            result = result.and(done);
        }
        result
    }

    /// Before credentials of binding `i` are changed on their own: [`settle`]s it.
    async fn settle(&self, i: usize) -> Result<(), StoreError> {
        let cfg = self.config.read().await;
        let store = self.store();
        let mut withheld = self.withheld.lock().unwrap_or_else(|p| p.into_inner());
        settle(&store, &cfg, withheld[i], i)?;
        withheld[i] = false;
        Ok(())
    }

    /// Whether the stored credentials of binding `i` must not be used.
    pub(crate) fn withheld(&self, i: usize) -> bool {
        self.withheld.lock().unwrap_or_else(|p| p.into_inner())[i]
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
    let json = serde_json::to_vec_pretty(cfg)?;
    let written = std::fs::write(&tmp, json).and_then(|()| {
        #[cfg(test)]
        if path.with_extension(TEST_UNWRITABLE).exists() {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        std::fs::rename(&tmp, path)
    });
    if written.is_err() {
        // Not one more at every try.
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(written?)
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

    /// A data folder whose configuration file is the default one with `ups` in it, as an older
    /// version may have left it.
    fn stored(ups: serde_json::Value) -> (PathBuf, StoreKey) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("nlm-app-stored-{}-{}-{n}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        write_ups(&dir, ups);
        let key = crate::keyfile::load_or_create(&paths::key_path(&dir)).unwrap();
        (dir, key)
    }

    fn write_ups(dir: &Path, ups: serde_json::Value) {
        let mut cfg = serde_json::to_value(AppConfig::default()).unwrap();
        cfg["smtp"]["port"] = 2525.into();
        cfg["ups"] = ups;
        std::fs::write(paths::config_path(dir), cfg.to_string()).unwrap();
    }

    /// The notifications about adjusted settings.
    fn adjusted_notes(app: &App) -> Vec<nlm_core::notification::Notification> {
        let all = app.store().list_notifications(&Query::default()).unwrap();
        all.into_iter().filter(|n| n.title.contains("設定值已調整")).collect()
    }

    fn old_ups() -> serde_json::Value {
        // Without the fields newer versions added.
        serde_json::json!({
            "enabled": true, "host": "127.0.0.1", "port": 9, "ups_name": "qnapups", "poll_secs": 7,
            "shutdown": {
                "enabled": true, "battery_percent": 0, "runtime_secs": 100_000, "delay_secs": 45,
                "action": "sleep", "trust_fsd": true
            }
        })
    }

    /// Numbers stored before there were limits: moved to the nearest limit, written back and
    /// reported once; UPS monitoring runs, and nothing else changes.
    #[tokio::test]
    async fn stored_shutdown_numbers_are_adjusted_once() {
        let (dir, key) = stored(old_ups());
        let before = load_config(&paths::config_path(&dir)).unwrap();
        let mut expected = before.clone();
        expected.ups.shutdown.battery_percent = 1;
        expected.ups.shutdown.runtime_secs = 7200;
        assert!(before.ups.issue().is_some() && before.ups.shutdown.on_link_loss);
        for start in 0..3 {
            let app = App::open(&dir, &key).await.unwrap();
            assert_eq!(app.config().await, expected);
            assert_eq!(load_config(&paths::config_path(&dir)).unwrap(), expected);
            let notes = adjusted_notes(&app);
            assert_eq!(notes.len(), 1, "start {start}");
            let n = &notes[0];
            assert_eq!(n.source, Source::System);
            for line in [
                "電量低於：0 % 改為 1 %（允許範圍 1～100 %）",
                "剩餘時間低於：100000 秒改為 7200 秒（允許範圍 30～7200 秒）",
            ] {
                assert!(n.body.lines().any(|l| l == line), "{}", n.body);
            }
            assert!(!n.body.contains("倒數"), "{}", n.body);
            if start == 0 {
                let (_tx, rx) = tokio::sync::watch::channel(false);
                let h = crate::ups::start(app.clone(), rx);
                for _ in 0..250 {
                    if !h.status().target.is_empty() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                assert_eq!(h.status().target, "qnapups@127.0.0.1:9", "not monitored");
            }
        }
        // Edited to the same numbers later: that is another time. Within minutes the repeat is
        // merged into the first notification, which comes back unread.
        let app = App::open(&dir, &key).await.unwrap();
        let first = adjusted_notes(&app)[0].id;
        app.store().set_read(&[first], true, now()).unwrap();
        drop(app);
        write_ups(&dir, old_ups());
        let app = App::open(&dir, &key).await.unwrap();
        let notes = adjusted_notes(&app);
        assert_eq!((notes.len(), notes[0].read), (1, false));
        // Other numbers are a notification of their own.
        let mut other = old_ups();
        other["shutdown"]["delay_secs"] = 0.into();
        write_ups(&dir, other);
        let app = App::open(&dir, &key).await.unwrap();
        assert_eq!(adjusted_notes(&app).len(), 2);
        write_ups(&dir, old_ups());
        let app = App::open(&dir, &key).await.unwrap();
        assert_eq!(adjusted_notes(&app).len(), 2);
        assert_eq!(app.config().await, expected);
        assert_eq!(load_config(&paths::config_path(&dir)).unwrap(), expected);
    }

    /// Also while the automatic shutdown is off, so that switching it on works; and numbers
    /// within the limits are left alone, without a notification.
    #[tokio::test]
    async fn stored_shutdown_numbers_while_off_and_within_the_limits() {
        let mut ups = old_ups();
        ups["shutdown"]["enabled"] = false.into();
        ups["enabled"] = false.into();
        let (dir, key) = stored(ups);
        let app = App::open(&dir, &key).await.unwrap();
        assert_eq!(adjusted_notes(&app).len(), 1);
        let mut cfg = app.config().await;
        cfg.ups.shutdown.enabled = true;
        let r = app.handle(Request::SetConfig(cfg), true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");

        let mut ups = old_ups();
        ups["shutdown"]["battery_percent"] = 100.into();
        ups["shutdown"]["runtime_secs"] = 30.into();
        let (dir, key) = stored(ups);
        let file = std::fs::read(paths::config_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        assert!(adjusted_notes(&app).is_empty());
        assert_eq!(std::fs::read(paths::config_path(&dir)).unwrap(), file, "not rewritten");
    }

    /// The file cannot be written: the adjusted numbers are used all the same, each start tries
    /// again, and the user hears of it once.
    #[tokio::test]
    async fn adjusted_numbers_that_cannot_be_written() {
        let (dir, key) = stored(old_ups());
        let file = paths::config_path(&dir);
        let old = std::fs::read(&file).unwrap();
        let block = file.with_extension(TEST_UNWRITABLE);
        std::fs::write(&block, "").unwrap();
        for start in 0..3 {
            let app = App::open(&dir, &key).await.unwrap();
            assert_eq!(app.config().await.ups.issue(), None);
            assert_eq!(app.config().await.ups.shutdown.battery_percent, 1);
            assert_eq!(std::fs::read(&file).unwrap(), old);
            let notes = adjusted_notes(&app);
            assert_eq!(notes.len(), 1, "start {start}");
            // Read by the user: a repeat would come back unread.
            assert_eq!(notes[0].read, start > 0, "start {start}");
            app.store().set_read(&[notes[0].id], true, now()).unwrap();
        }
        let left = std::fs::read_dir(&dir).unwrap().flatten();
        let left: Vec<_> = left.map(|e| e.file_name()).collect();
        assert!(!left.iter().any(|n| n.to_string_lossy().ends_with(".tmp")), "{left:?}");
        std::fs::remove_file(&block).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        assert!(adjusted_notes(&app)[0].read);
        assert_eq!(load_config(&file).unwrap(), app.config().await);
        drop(app);
        // Written: the same numbers again are news again.
        write_ups(&dir, old_ups());
        let app = App::open(&dir, &key).await.unwrap();
        assert!(!adjusted_notes(&app)[0].read);
    }

    /// Whoever sends them (control center, `nlm-cli config set`, apply-config): numbers of the
    /// automatic shutdown outside their limits are not stored while it is on.
    #[tokio::test]
    async fn shutdown_numbers_are_checked_on_saving() {
        use nlm_core::ups::ShutdownNumber;
        let (dir, app) = app().await;
        let mut good = app.config().await;
        good.ups.enabled = true;
        good.ups.host = "nas".into();
        good.ups.shutdown.enabled = true;
        assert!(matches!(
            app.handle(Request::SetConfig(good.clone()), true).await,
            Response::Ok
        ));
        let file = std::fs::read(paths::config_path(&dir)).unwrap();
        for n in ShutdownNumber::ALL {
            let (min, max) = n.range().into_inner();
            for bad in [min - 1, max + 1, u32::MAX] {
                let mut cfg = good.clone();
                *n.of(&mut cfg.ups.shutdown) = bad;
                match app.handle(Request::SetConfig(cfg.clone()), true).await {
                    Response::Error {
                        code: ErrorCode::BadRequest,
                        message,
                    } => assert!(message.contains(&max.to_string()), "{message}"),
                    r => panic!("{n:?} {bad}: {r:?}"),
                }
                assert_eq!(app.config().await, good);
                assert_eq!(std::fs::read(paths::config_path(&dir)).unwrap(), file);
            }
            for limit in [min, max] {
                let mut cfg = good.clone();
                *n.of(&mut cfg.ups.shutdown) = limit;
                let r = app.handle(Request::SetConfig(cfg), true).await;
                assert!(matches!(r, Response::Ok), "{n:?} {limit}: {r:?}");
            }
            app.handle(Request::SetConfig(good.clone()), true).await;
        }
        // Off: other settings can be saved, whatever the numbers are; switching it on cannot.
        let mut off = good.clone();
        (off.ups.shutdown.enabled, off.ups.shutdown.delay_secs) = (false, 0);
        off.smtp.port = 2525;
        let r = app.handle(Request::SetConfig(off.clone()), true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        off.ups.shutdown.enabled = true;
        let r = app.handle(Request::SetConfig(off), true).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        assert!(!app.config().await.ups.shutdown.enabled);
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
            App::stored_secret_elsewhere(&app.config().await, &nas("http://10.0.0.9", false, Some("x"))),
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

    /// NAS and UPS credentials stored and bound to their addresses; then `unreadable` cannot be
    /// read.
    async fn bound_app(unreadable: &str) -> (PathBuf, Arc<App>, AppConfig) {
        let (dir, app) = app().await;
        let mut cfg = app.config().await;
        cfg.nas.url = "https://192.168.137.92".into();
        cfg.ups.host = "192.168.137.92".into();
        for r in [
            Request::SetNasUsername(Some("admin".into())),
            Request::SetNasPassword(Some("pw".into())),
            Request::SetUpsPassword(Some("123456".into())),
            Request::SetConfig(cfg.clone()),
        ] {
            let r = app.handle(r, true).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
        }
        app.set_secret(TEST_UNREADABLE, Some(unreadable.as_bytes())).unwrap();
        (dir, app, cfg)
    }

    const STORED: [&str; 3] = [
        crate::nas::SECRET_USERNAME,
        crate::nas::SECRET_PASSWORD,
        crate::ups::SECRET_PASSWORD,
    ];

    /// Which of [`STORED`] are still there.
    fn kept(app: &App) -> [bool; 3] {
        STORED.map(|s| app.secret(s).is_some())
    }

    async fn save(app: &App, dir: &Path, cfg: &AppConfig) {
        let r = app.handle(Request::SetConfig(cfg.clone()), true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        // In effect and in the file.
        assert_eq!(app.config().await.ups, cfg.ups);
        assert_eq!(load_config(&paths::config_path(dir)).unwrap().ups, cfg.ups);
    }

    /// I7: credentials or their binding cannot be read. With the same addresses, settings can
    /// be saved and nothing is lost; with others, the old credentials are gone.
    #[tokio::test]
    async fn unreadable_credentials_do_not_block_settings_or_move() {
        for name in STORED.into_iter().chain(["bind.nas", "bind.ups"]) {
            let (dir, app, mut cfg) = bound_app(name).await;
            cfg.ups.poll_secs = 9;
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [true; 3], "{name}");
            // One address, then both at once.
            cfg.ups.host = "10.6.6.6".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [true, true, false], "{name}");

            let (dir, app, mut cfg) = bound_app(name).await;
            cfg.ups.host = "10.6.6.6".into();
            cfg.nas.url = "https://10.6.6.7".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [false; 3], "{name}");
        }
    }

    /// I7: a password entered together with the new address belongs to it, readable or not.
    #[tokio::test]
    async fn an_unreadable_fresh_password_goes_with_its_address() {
        for name in [crate::ups::SECRET_PASSWORD, "bind.ups"] {
            let (dir, app, mut cfg) = bound_app(name).await;
            app.handle(Request::SetUpsPassword(Some("new".into())), true).await;
            cfg.ups.host = "10.6.6.6".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [true; 3], "{name}");
            app.set_secret(TEST_UNREADABLE, None).unwrap();
            assert_eq!(app.secret("bind.ups").unwrap(), b"10.6.6.6:3493", "{name}");
        }
    }

    /// I7: the service starts. Without the binding nobody can tell whether the configuration
    /// file was edited, so those credentials are dropped.
    #[tokio::test]
    async fn unreadable_credentials_do_not_stop_the_start() {
        for (name, left) in [
            (STORED[1], [true; 3]),
            (STORED[2], [true; 3]),
            ("bind.nas", [false, false, true]),
            ("bind.ups", [true, true, false]),
        ] {
            let (dir, app, mut cfg) = bound_app(name).await;
            drop(app);
            let key = crate::keyfile::load_or_create(&paths::key_path(&dir)).unwrap();
            let app = App::open(&dir, &key).await.unwrap();
            assert_eq!(kept(&app), left, "{name}");
            drop(app);
            // Edited by hand: gone in any case.
            cfg.ups.host = "10.6.6.6".into();
            save_config(&paths::config_path(&dir), &cfg).unwrap();
            let app = App::open(&dir, &key).await.unwrap();
            assert!(!kept(&app)[2], "{name}");
        }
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

    const NAS_AT: &str = "https://192.168.137.92";
    const UPS_AT: &str = "192.168.137.92";
    /// Values no log text may contain.
    const ENTERED: [&str; 3] = ["nas-account-7f", "nas-pass-3c", "ups-pass-9d"];

    /// Enters the NAS account and the UPS password.
    async fn enter(app: &App, values: [&str; 3]) {
        for r in [
            Request::SetNasUsername(Some(values[0].into())),
            Request::SetNasPassword(Some(values[1].into())),
            Request::SetUpsPassword(Some(values[2].into())),
        ] {
            let r = app.handle(r, true).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
        }
    }

    /// As if the credentials had been entered `secs` earlier.
    fn age(app: &App, secs: i64) {
        for at in app.fresh.lock().unwrap().iter_mut() {
            assert_ne!(*at, 0, "nothing was entered");
            *at -= secs;
        }
    }

    /// The addresses the credentials are bound to.
    fn bound(app: &App) -> [Option<String>; 2] {
        ["bind.nas", "bind.ups"].map(|b| app.secret(b).map(|v| String::from_utf8(v).unwrap()))
    }

    /// The configured addresses saved, no credentials yet.
    async fn addressed_app() -> (PathBuf, Arc<App>, AppConfig) {
        let (dir, app) = app().await;
        let mut cfg = app.config().await;
        cfg.nas.url = NAS_AT.into();
        cfg.nas.verify_tls = true;
        cfg.ups.host = UPS_AT.into();
        save(&app, &dir, &cfg).await;
        assert_eq!(bound(&app), [None, None]);
        (dir, app, cfg)
    }

    /// I8: credentials entered on their own belong to the address configured then. However much
    /// later the address changes, they are deleted and not kept for the new one.
    #[tokio::test]
    async fn credentials_entered_alone_stay_with_the_address_of_then() {
        for later in [FRESH_SECS + 1, 3600, 400 * 86_400] {
            let (dir, app, mut cfg) = addressed_app().await;
            enter(&app, ENTERED).await;
            assert_eq!(
                bound(&app),
                [Some(NAS_AT.into()), Some(format!("{UPS_AT}:3493"))],
                "{later}"
            );
            age(&app, later);
            cfg.nas.url = "https://10.6.6.7".into();
            cfg.ups.host = "10.6.6.6".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [false; 3], "{later}");
            assert_eq!(bound(&app), [None, None], "{later}");
            assert_eq!(crate::ups::password(&app).unwrap(), "", "{later}");
        }
        // One of the two addresses: only its credentials.
        for (nas, left) in [(true, [false, false, true]), (false, [true, true, false])] {
            let (dir, app, mut cfg) = addressed_app().await;
            enter(&app, ENTERED).await;
            age(&app, FRESH_SECS + 1);
            match nas {
                true => cfg.nas.url = "https://10.6.6.7".into(),
                false => cfg.ups.port = 3494,
            }
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), left, "{nas}");
        }
    }

    /// The control centre sends the new password, then the new address: the password is for
    /// the new address, whether or not there were credentials before.
    #[tokio::test]
    async fn credentials_entered_with_a_new_address_go_with_it() {
        for had in [false, true] {
            let (dir, app, mut cfg) = addressed_app().await;
            if had {
                enter(&app, ["old-account", "old-pass", "old-ups"]).await;
                age(&app, 3600);
            }
            enter(&app, ENTERED).await;
            age(&app, FRESH_SECS - 10);
            cfg.nas.url = "https://10.6.6.7".into();
            cfg.ups.host = "10.6.6.6".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(
                STORED.map(|s| app.secret(s).unwrap()),
                ENTERED.map(|v| v.as_bytes().to_vec())
            );
            assert_eq!(
                bound(&app),
                [Some("https://10.6.6.7".into()), Some("10.6.6.6:3493".into())],
                "{had}"
            );
            // Bound there from now on.
            cfg.nas.url = "https://10.6.6.8".into();
            cfg.ups.host = "10.6.6.9".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [false; 3], "{had}");
        }
    }

    /// The password first, the first address within [`FRESH_SECS`]: the password is for it.
    #[tokio::test]
    async fn credentials_entered_before_the_first_address_are_for_it() {
        let (dir, app) = app().await;
        let mut cfg = app.config().await;
        assert!(cfg.nas.url.is_empty() && cfg.ups.host.is_empty());
        enter(&app, ENTERED).await;
        age(&app, FRESH_SECS - 10);
        cfg.nas.url = NAS_AT.into();
        cfg.nas.verify_tls = true;
        cfg.ups.host = UPS_AT.into();
        save(&app, &dir, &cfg).await;
        assert_eq!(
            STORED.map(|s| app.secret(s).unwrap()),
            ENTERED.map(|v| v.as_bytes().to_vec())
        );
        assert_eq!(bound(&app), [Some(NAS_AT.into()), Some(format!("{UPS_AT}:3493"))]);
        assert_eq!(crate::ups::password(&app).unwrap(), ENTERED[2]);
    }

    /// The three requests that store credentials, and the binding of each.
    fn entering() -> [(Request, usize); 3] {
        [
            (Request::SetNasUsername(Some(ENTERED[0].into())), 0),
            (Request::SetNasPassword(Some(ENTERED[1].into())), 0),
            (Request::SetUpsPassword(Some(ENTERED[2].into())), 1),
        ]
    }

    /// I8: each request binds what it stores, also when it is the only one sent.
    #[tokio::test]
    async fn each_credential_request_binds_on_its_own() {
        for (n, (request, i)) in entering().into_iter().enumerate() {
            let (dir, app, mut cfg) = addressed_app().await;
            let r = app.handle(request, true).await;
            assert!(matches!(r, Response::Ok), "{n}: {r:?}");
            assert!(kept(&app)[n], "{n}");
            assert_eq!(bound(&app)[i], Some(bind_target(i, &cfg)), "{n}");
            app.fresh.lock().unwrap()[i] -= FRESH_SECS + 1;
            cfg.nas.url = "https://10.6.6.7".into();
            cfg.ups.host = "10.6.6.6".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [false; 3], "{n}");
            assert_eq!(bound(&app), [None, None], "{n}");
        }
    }

    /// Credentials that cannot be bound are not stored: unbound, a later address would take
    /// them. The request fails and nothing has changed.
    #[tokio::test]
    async fn a_credential_that_cannot_be_bound_is_not_stored() {
        for (n, (request, i)) in entering().into_iter().enumerate() {
            let (_dir, app, _) = addressed_app().await;
            app.set_secret(TEST_BINDING_UNWRITABLE, Some(BINDINGS[i].0.as_bytes()))
                .unwrap();
            let r = app.handle(request, true).await;
            assert!(
                matches!(
                    r,
                    Response::Error {
                        code: ErrorCode::Internal,
                        ..
                    }
                ),
                "{n}: {r:?}"
            );
            assert_eq!(kept(&app), [false; 3], "{n}");
            assert_eq!(bound(&app), [None, None], "{n}");
            assert_eq!(*app.fresh.lock().unwrap(), [0; 2], "{n}");
        }
    }

    /// The clock set back after credentials were entered: they are not taken for new ones.
    #[tokio::test]
    async fn credentials_dated_after_now_are_not_new() {
        let (dir, app, mut cfg) = addressed_app().await;
        enter(&app, ENTERED).await;
        age(&app, -3600);
        cfg.nas.url = "https://10.6.6.7".into();
        cfg.ups.host = "10.6.6.6".into();
        save(&app, &dir, &cfg).await;
        assert_eq!(kept(&app), [false; 3]);
        assert_eq!(bound(&app), [None, None]);
    }

    /// Clearing is not entering: what is left of the old credentials does not go to an address
    /// set right after.
    #[tokio::test]
    async fn clearing_credentials_does_not_make_the_rest_new() {
        for clear in [
            Request::SetNasUsername(None),
            Request::SetNasPassword(None),
            Request::SetUpsPassword(None),
        ] {
            let (dir, app, mut cfg) = addressed_app().await;
            enter(&app, ENTERED).await;
            age(&app, 3600);
            let r = app.handle(clear.clone(), true).await;
            assert!(matches!(r, Response::Ok), "{clear:?}: {r:?}");
            assert_eq!(kept(&app).iter().filter(|k| **k).count(), 2, "{clear:?}");
            cfg.nas.url = "https://10.6.6.7".into();
            cfg.ups.host = "10.6.6.6".into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [false; 3], "{clear:?}");
            assert_eq!(bound(&app), [None, None], "{clear:?}");
            assert_eq!(crate::ups::password(&app).unwrap(), "", "{clear:?}");
        }
    }

    /// Credentials entered before there is an address are bound to there being none: an
    /// address set later than [`FRESH_SECS`] does not get them, with or without another save
    /// of the settings in between.
    #[tokio::test]
    async fn credentials_entered_long_before_the_first_address_are_deleted() {
        for save_between in [false, true] {
            let (dir, app) = app().await;
            let mut cfg = app.config().await;
            assert!(cfg.nas.url.is_empty() && cfg.ups.host.is_empty());
            enter(&app, ENTERED).await;
            age(&app, FRESH_SECS + 1);
            if save_between {
                cfg.ups.poll_secs = 9;
                save(&app, &dir, &cfg).await;
                assert_eq!(kept(&app), [true; 3]);
            }
            cfg.nas.url = NAS_AT.into();
            cfg.ups.host = UPS_AT.into();
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [false; 3], "{save_between}");
            assert_eq!(bound(&app), [None, None], "{save_between}");
            assert_eq!(crate::ups::password(&app).unwrap(), "", "{save_between}");
        }
    }

    /// What a fake device was sent: the account of every login.
    type Heard = Arc<Mutex<Vec<String>>>;

    fn b64(v: &str) -> String {
        crate::smtpc::b64(v.as_bytes())
    }

    /// A QTS that refuses every login and notes "user:base64 password" of it.
    async fn fake_qts() -> (String, Heard) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let heard = Heard::default();
        let notes = heard.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let part = |key: &str| {
                    let v = req.split_once(key).map_or("", |(_, r)| r);
                    v.split(['&', ' ']).next().unwrap_or("").replace("%3D", "=")
                };
                notes
                    .lock()
                    .unwrap()
                    .push(format!("{}:{}", part("user="), part("pwd=")));
                let body = "<QDocRoot><authPassed><![CDATA[0]]></authPassed></QDocRoot>";
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                let _ = s.write_all(format!("{head}{body}").as_bytes()).await;
            }
        });
        (url, heard)
    }

    /// A NUT server that accepts every login and notes the PASSWORD lines.
    async fn fake_upsd() -> (u16, Heard) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let heard = Heard::default();
        let notes = heard.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let notes = notes.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if let Some(p) = line.strip_prefix("PASSWORD ") {
                            notes.lock().unwrap().push(p.trim_matches('"').to_string());
                        }
                        let answer = match line.split(' ').next() {
                            Some("USERNAME" | "PASSWORD" | "LOGIN" | "INSTCMD") => "OK\n",
                            _ => "ERR UNKNOWN-COMMAND\n",
                        };
                        if w.write_all(answer.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (port, heard)
    }

    /// Once something reads settings and credentials together, `change` is sent from another
    /// thread right between the two and gets time to finish there, which it must not.
    /// Returns whether the point was reached.
    fn change_between(app: &Arc<App>, change: Request) -> Arc<std::sync::atomic::AtomicBool> {
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (app2, seen, rt) = (app.clone(), reached.clone(), tokio::runtime::Handle::current());
        *app.between.lock().unwrap() = Some(Box::new(move || {
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
            let (done, wait) = std::sync::mpsc::channel();
            rt.spawn(async move {
                let r = app2.handle(change, true).await;
                let _ = done.send(matches!(r, Response::Ok));
            });
            let r = wait.recv_timeout(std::time::Duration::from_millis(500));
            assert!(r.is_err(), "the settings changed in the middle of a read");
        }));
        reached
    }

    /// Everything that logs in with stored credentials gets the address and the credentials of
    /// one configuration, also when the settings change while it reads them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn address_and_credentials_are_read_together() {
        let (url, heard_nas) = fake_qts().await;
        let (port, heard_ups) = fake_upsd().await;
        for reader in ["probe", "poller", "command"] {
            let (_dir, app) = app().await;
            let mut cfg = app.config().await;
            (cfg.nas.enabled, cfg.nas.url) = (true, url.clone());
            (cfg.ups.enabled, cfg.ups.host, cfg.ups.port) = (true, "127.0.0.1".into(), port);
            cfg.ups.username = "monitor".into();
            let r = app.handle(Request::SetConfig(cfg.clone()), true).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            enter(&app, ENTERED).await;
            age(&app, 3600);
            heard_nas.lock().unwrap().clear();
            heard_ups.lock().unwrap().clear();
            // Another address without credentials: the stored ones are deleted.
            cfg.nas.url = "http://127.0.0.1:9".into();
            (cfg.ups.host, cfg.ups.enabled) = ("127.0.0.2".into(), false);
            let reached = change_between(&app, Request::SetConfig(cfg));
            let (_stop, rx) = tokio::sync::watch::channel(false);
            match reader {
                "probe" => drop(app.handle(Request::NasProbe, true).await),
                "command" => drop(crate::ups::commands(&app, Some("beeper.toggle")).await),
                _ => {
                    crate::nas::start(app.clone(), rx);
                    for _ in 0..200 {
                        if !heard_nas.lock().unwrap().is_empty() {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                }
            }
            assert!(reached.load(std::sync::atomic::Ordering::SeqCst), "{reader}");
            let (nas, ups) = (heard_nas.lock().unwrap().clone(), heard_ups.lock().unwrap().clone());
            match reader {
                "command" => assert_eq!(ups, [ENTERED[2]]),
                _ => assert_eq!(nas, [format!("{}:{}", ENTERED[0], b64(ENTERED[1]))], "{reader}"),
            }
        }
    }

    /// Credentials from before a change; [`ENTERED`] are the new ones.
    const OLD: [&str; 3] = ["old-account-2b", "old-pass-4e", "old-ups-6a"];

    /// [NAS user name, NAS password, UPS password]; None: left as it is.
    fn credentials(v: [Option<&str>; 3]) -> DeviceCredentials {
        let [nas_username, nas_password, ups_password] =
            v.map(|v| v.map_or(SecretChange::Keep, |v| SecretChange::Set(v.into())));
        DeviceCredentials {
            nas_username,
            nas_password,
            ups_password,
            ..Default::default()
        }
    }

    async fn apply(app: &App, config: &AppConfig, credentials: &DeviceCredentials) -> Response {
        let (config, credentials) = (config.clone(), credentials.clone());
        app.handle(Request::SetConfigWithCredentials { config, credentials }, true)
            .await
    }

    /// The configured addresses with [`OLD`], entered long ago.
    async fn old_app() -> (PathBuf, Arc<App>, AppConfig) {
        let (dir, app, cfg) = addressed_app().await;
        enter(&app, OLD).await;
        age(&app, 3600);
        (dir, app, cfg)
    }

    /// `cfg` with both devices at another address.
    fn elsewhere(cfg: &AppConfig) -> AppConfig {
        let mut cfg = cfg.clone();
        cfg.nas.url = "https://10.6.6.7".into();
        cfg.ups.host = "10.6.6.6".into();
        cfg
    }

    /// What would be sent now, and where.
    async fn in_use(app: &App) -> ([String; 2], [String; 3]) {
        let (nas, user, pw) = app.nas_access().await;
        let (ups, ups_pw) = app.ups_access().await;
        let ups_pw = ups_pw.unwrap();
        // The poller's way to the same password.
        assert_eq!(crate::ups::password(app).unwrap(), ups_pw);
        ([nas.url, ups.host], [user, pw, ups_pw])
    }

    fn owned<const N: usize>(v: [&str; N]) -> [String; N] {
        v.map(String::from)
    }

    /// New addresses with new credentials, one device or both: in effect together, whenever the
    /// old ones were entered, and still so after a restart. The other device keeps its own.
    #[tokio::test]
    async fn settings_and_credentials_take_effect_together() {
        for (nas, ups) in [(true, true), (true, false), (false, true)] {
            let (dir, app, before) = old_app().await;
            let mut cfg = elsewhere(&before);
            let mut new = ENTERED.map(Some);
            let mut want = ENTERED;
            if !nas {
                cfg.nas = before.nas.clone();
                (new[0], new[1], want[0], want[1]) = (None, None, OLD[0], OLD[1]);
            }
            if !ups {
                cfg.ups = before.ups.clone();
                (new[2], want[2]) = (None, OLD[2]);
            }
            let r = apply(&app, &cfg, &credentials(new)).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            let at = [cfg.nas.url.clone(), cfg.ups.host.clone()];
            let binding = [0, 1].map(|i| Some(bind_target(i, &cfg)));
            assert_eq!(in_use(&app).await, (at.clone(), owned(want)));
            assert_eq!(bound(&app), binding);
            assert_eq!(load_config(&paths::config_path(&dir)).unwrap(), cfg);
            drop(app);
            let app = reopen(&dir).await;
            assert_eq!(in_use(&app).await, (at, owned(want)));
            assert_eq!(bound(&app), binding);
            // They belong to these addresses: not entered for the next ones.
            let r = apply(&app, &elsewhere(&before), &Default::default()).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            cfg.nas.url = "https://10.6.6.8".into();
            cfg.ups.host = "10.6.6.9".into();
            let r = apply(&app, &cfg, &Default::default()).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            assert_eq!((kept(&app), bound(&app)), ([false; 3], [None, None]));
        }
    }

    /// Only the addresses: the old credentials are deleted. Only the credentials: nothing else
    /// changes. Cleared: gone, the rest stays with its address.
    #[tokio::test]
    async fn addresses_or_credentials_alone() {
        let (_dir, app, cfg) = old_app().await;
        let r = apply(&app, &elsewhere(&cfg), &Default::default()).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        assert_eq!((kept(&app), bound(&app)), ([false; 3], [None, None]));

        for n in 0..3 {
            let (_dir, app, cfg) = old_app().await;
            let (mut new, mut want) = ([None; 3], OLD);
            (new[n], want[n]) = (Some(ENTERED[n]), ENTERED[n]);
            let r = apply(&app, &cfg, &credentials(new)).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            assert_eq!(in_use(&app).await, (owned([NAS_AT, UPS_AT]), owned(want)));
            assert_eq!(app.config().await, cfg);

            let mut change = DeviceCredentials::default();
            *[
                &mut change.nas_username,
                &mut change.nas_password,
                &mut change.ups_password,
            ][n] = SecretChange::Clear;
            let r = apply(&app, &cfg, &change).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            want[n] = "";
            assert_eq!(in_use(&app).await, (owned([NAS_AT, UPS_AT]), owned(want)));
            // Clearing is not entering: another address gets nothing of the rest.
            let (_dir, app, cfg) = old_app().await;
            let r = apply(&app, &elsewhere(&cfg), &change).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            assert_eq!((kept(&app), bound(&app)), ([false; 3], [None, None]), "{n}");
        }
    }

    /// Accepted in T-005: the NAS user name and password have one binding. When only one of the
    /// two is entered with a new address, the other goes along.
    #[tokio::test]
    async fn half_a_nas_account_takes_the_other_half_along() {
        let (_dir, app, cfg) = old_app().await;
        let r = apply(&app, &elsewhere(&cfg), &credentials([None, Some(ENTERED[1]), None])).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        assert_eq!(in_use(&app).await.1, owned([OLD[0], ENTERED[1], ""]));
    }

    /// Settings or credentials refused, no administrator, or a file that cannot be written: an
    /// error without any of the values, and nothing has changed.
    #[tokio::test]
    async fn refused_settings_change_no_credential() {
        type Spoil = fn(&mut AppConfig, &mut DeviceCredentials);
        let cases: [(&str, Spoil); 7] = [
            ("not elevated", |_, _| ()),
            ("file", |_, _| ()),
            ("ports", |c, _| {
                c.network.mode = nlm_core::config::NetworkMode::ManagedOnly;
                c.network.interface_id = Some("{test}".into());
                c.syslog.enabled = true;
                c.snmp.enabled = true;
                c.snmp.port = c.syslog.port;
            }),
            ("ups", |c, _| {
                c.ups.enabled = true;
                c.ups.ups_name.clear();
            }),
            ("user name", |_, d| {
                d.nas_username = SecretChange::Set(format!("{}\n", "secret-1").repeat(2))
            }),
            ("nas password", |_, d| {
                d.nas_password = SecretChange::Set("secret-2\r\n".into())
            }),
            ("ups password", |_, d| {
                d.ups_password = SecretChange::Set("secret-3".repeat(1024))
            }),
        ];
        for (name, spoil) in cases {
            let (dir, app, before) = old_app().await;
            let file = paths::config_path(&dir);
            let bytes = std::fs::read(&file).unwrap();
            let (mut config, mut credentials) = (elsewhere(&before), credentials(ENTERED.map(Some)));
            spoil(&mut config, &mut credentials);
            if name == "file" {
                std::fs::write(file.with_extension(TEST_UNWRITABLE), b"").unwrap();
            }
            let request = Request::SetConfigWithCredentials { config, credentials };
            let r = app.handle(request, name != "not elevated").await;
            let Response::Error { code, message } = r else {
                panic!("{name}: {r:?}")
            };
            let want = match name {
                "not elevated" => ErrorCode::Forbidden,
                "file" => ErrorCode::Internal,
                _ => ErrorCode::BadRequest,
            };
            assert_eq!(code, want, "{name}");
            assert!(name != "ports" || message.contains("same UDP port"), "{message}");
            for value in ENTERED.into_iter().chain(OLD).chain(["secret-"]) {
                assert!(!message.contains(value), "{name}: {message}");
            }
            assert_eq!(app.config().await, before, "{name}");
            assert_eq!(std::fs::read(&file).unwrap(), bytes, "{name}");
            assert_eq!(in_use(&app).await, (owned([NAS_AT, UPS_AT]), owned(OLD)), "{name}");
            assert_eq!(bound(&app), [0, 1].map(|i| Some(bind_target(i, &before))), "{name}");
        }
    }

    /// The credentials in use are those of the address in use (or missing), and never half old
    /// and half new.
    async fn assert_paired(app: &App, step: &str) {
        let ([url, host], [user, pw, ups]) = in_use(app).await;
        let moved = [url != NAS_AT, host != UPS_AT];
        for (i, v, is_new) in [(0, &user, moved[0]), (1, &pw, moved[0]), (2, &ups, moved[1])] {
            // At the old address, new ones are fine: there may have been no other address.
            let ok = v.is_empty() || v == ENTERED[i] || (v == OLD[i] && !is_new);
            assert!(ok, "{step}: {v} at {url} / {host}");
        }
        if !user.is_empty() && !pw.is_empty() {
            assert_eq!(user == ENTERED[0], pw == ENTERED[1], "{step}: {user} with {pw}");
        }
    }

    /// Every write to the database fails or is where the service stops, one after the other:
    /// the request says so; before and after a restart no credential is paired with an address
    /// it was not entered for, and entering them again works.
    #[tokio::test]
    async fn an_interrupted_change_never_mixes_addresses_and_credentials() {
        let none = DeviceCredentials::default();
        let all = credentials(ENTERED.map(Some));
        let clear = DeviceCredentials {
            nas_username: SecretChange::Clear,
            nas_password: SecretChange::Clear,
            ups_password: SecretChange::Clear,
            ..Default::default()
        };
        let jobs = [(true, &all, 9), (false, &all, 9), (true, &none, 5), (false, &clear, 5)];
        for (n, (moved, new, at_least)) in jobs.into_iter().enumerate() {
            // From step k on, every write fails; or only that one.
            for once in [false, true] {
                let mut k = 0;
                loop {
                    let step = format!("case {n}, step {k}, once: {once}");
                    let (dir, app, before) = old_app().await;
                    let cfg = if moved { elsewhere(&before) } else { before.clone() };
                    let fail = format!("{k}{}", if once { "!" } else { "" });
                    app.set_secret(TEST_WRITES_LEFT, Some(fail.as_bytes())).unwrap();
                    let r = apply(&app, &cfg, new).await;
                    app.set_secret(TEST_WRITES_LEFT, None).unwrap();
                    if matches!(r, Response::Ok) {
                        break;
                    }
                    let Response::Error { code, message } = r else {
                        panic!("{step}: {r:?}")
                    };
                    assert_eq!(code, ErrorCode::Internal, "{step}");
                    assert!(message.contains("enter them again"), "{step}: {message}");
                    for value in ENTERED.into_iter().chain(OLD) {
                        assert!(!message.contains(value), "{step}: {message}");
                    }
                    // The settings are in the file, so they are in effect.
                    assert_eq!(app.config().await, cfg, "{step}");
                    assert_eq!(load_config(&paths::config_path(&dir)).unwrap(), cfg, "{step}");
                    assert_paired(&app, &step).await;
                    match k % 3 {
                        // The same request again.
                        0 => {}
                        // The commands of their own.
                        1 => {
                            for (r, _) in entering() {
                                let r = app.handle(r, true).await;
                                assert!(matches!(r, Response::Ok), "{step}: {r:?}");
                            }
                            assert_paired(&app, &step).await;
                        }
                        // A save of something else, then a restart.
                        _ => {
                            let r = apply(&app, &cfg, &none).await;
                            assert!(matches!(r, Response::Ok), "{step}: {r:?}");
                            assert_paired(&app, &step).await;
                        }
                    }
                    drop(app);
                    let app = reopen(&dir).await;
                    assert_eq!(app.config().await, cfg, "{step}");
                    assert_paired(&app, &step).await;
                    let r = apply(&app, &cfg, &all).await;
                    assert!(matches!(r, Response::Ok), "{step}: {r:?}");
                    assert_eq!(in_use(&app).await.1, owned(ENTERED), "{step}");
                    k += 1;
                }
                assert!(k >= at_least, "case {n}: only {k} steps");
            }
        }
    }

    /// The service stops right after a failed change, before anything else is saved.
    #[tokio::test]
    async fn a_restart_after_an_interrupted_change() {
        for k in 0.. {
            let step = format!("step {k}");
            let (dir, app, before) = old_app().await;
            app.set_secret(TEST_WRITES_LEFT, Some(k.to_string().as_bytes()))
                .unwrap();
            let r = apply(&app, &elsewhere(&before), &credentials(ENTERED.map(Some))).await;
            app.set_secret(TEST_WRITES_LEFT, None).unwrap();
            drop(app);
            let app = reopen(&dir).await;
            assert_paired(&app, &step).await;
            // None of the old ones is even stored: there is no address left they belong to.
            for (name, old) in STORED.into_iter().zip(OLD) {
                assert_ne!(app.secret(name).as_deref(), Some(old.as_bytes()), "{step}");
            }
            if matches!(r, Response::Ok) {
                return assert!(k >= 9);
            }
        }
    }

    /// The settings file is not flushed to the disk: after a power failure it can be the old
    /// one again, with the database as the change left it.
    #[tokio::test]
    async fn a_restart_with_the_old_settings_after_an_interrupted_change() {
        // All of them entered, and only the NAS password.
        for entered in [[true; 3], [false, true, false]] {
            for k in 0.. {
                let step = format!("{entered:?}, step {k}");
                let (dir, app, before) = old_app().await;
                let values = std::array::from_fn(|i| entered[i].then_some(ENTERED[i]));
                app.set_secret(TEST_WRITES_LEFT, Some(k.to_string().as_bytes()))
                    .unwrap();
                let r = apply(&app, &elsewhere(&before), &credentials(values)).await;
                app.set_secret(TEST_WRITES_LEFT, None).unwrap();
                drop(app);
                save_config(&paths::config_path(&dir), &before).unwrap();
                let app = reopen(&dir).await;
                for (name, new) in STORED.into_iter().zip(ENTERED) {
                    assert_ne!(app.secret(name).as_deref(), Some(new.as_bytes()), "{step}");
                }
                if matches!(r, Response::Ok) {
                    break;
                }
            }
        }
    }

    /// Withheld after a failure: half a NAS account entered on its own does not bring the old
    /// other half to the new address.
    #[tokio::test]
    async fn a_command_after_an_interrupted_change_revives_nothing() {
        let (dir, app, before) = old_app().await;
        let cfg = elsewhere(&before);
        app.set_secret(TEST_WRITES_LEFT, Some(b"0")).unwrap();
        let r = apply(&app, &cfg, &Default::default()).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        // Still stored, as they could not be deleted, but not used.
        assert_eq!(kept(&app), [true; 3]);
        assert_eq!(in_use(&app).await.1, owned(["", "", ""]));
        // Nor can a command use them while they cannot be deleted.
        let r = app.handle(Request::SetNasUsername(Some(ENTERED[0].into())), true).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        assert_eq!(in_use(&app).await.1, owned(["", "", ""]));
        app.set_secret(TEST_WRITES_LEFT, None).unwrap();
        let r = app.handle(Request::SetNasUsername(Some(ENTERED[0].into())), true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        assert_eq!(in_use(&app).await.1, owned([ENTERED[0], "", ""]));
        save(&app, &dir, &cfg).await;
        assert_eq!(in_use(&app).await.1, owned([ENTERED[0], "", ""]));
    }

    /// The devices change places again and again while the pollers run: no server is ever sent
    /// the credentials of the other address, and the NAS account is never half of each.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_server_gets_the_credentials_of_the_other_address() {
        let (_dir, app) = app().await;
        let places = [
            (fake_qts().await, fake_upsd().await, OLD),
            (fake_qts().await, fake_upsd().await, ENTERED),
        ];
        let (_stop, rx) = tokio::sync::watch::channel(false);
        app.attach_nas(crate::nas::start(app.clone(), rx.clone()));
        app.attach_ups(crate::ups::start(app.clone(), rx));
        for round in 0..6 {
            let ((url, heard_nas), (port, heard_ups), values) = &places[round % 2];
            heard_nas.lock().unwrap().clear();
            heard_ups.lock().unwrap().clear();
            let mut cfg = app.config().await;
            (cfg.nas.enabled, cfg.nas.url) = (true, url.clone());
            (cfg.ups.enabled, cfg.ups.host, cfg.ups.port) = (true, "127.0.0.1".into(), *port);
            (cfg.ups.username, cfg.ups.poll_secs) = ("monitor".into(), 1);
            let r = apply(&app, &cfg, &credentials(values.map(Some))).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            for _ in 0..500 {
                if !heard_nas.lock().unwrap().is_empty() && !heard_ups.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            for ((_, heard_nas), (_, heard_ups), values) in &places {
                let account = format!("{}:{}", values[0], b64(values[1]));
                assert!(heard_nas.lock().unwrap().iter().all(|h| *h == account), "{round}");
                assert!(heard_ups.lock().unwrap().iter().all(|h| h == values[2]), "{round}");
            }
            assert!(!heard_nas.lock().unwrap().is_empty(), "{round}: no login at the NAS");
            assert!(!heard_ups.lock().unwrap().is_empty(), "{round}: no login at the UPS");
        }
    }

    /// A test with stored credentials, which any user may start: they are read together with
    /// the address they may go to.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_test_uses_the_credentials_of_the_address_it_was_allowed_for() {
        for nas in [true, false] {
            let (_dir, app, cfg) = old_app().await;
            let change = Request::SetConfigWithCredentials {
                config: elsewhere(&cfg),
                credentials: credentials(ENTERED.map(Some)),
            };
            let reached = change_between(&app, change);
            let request = match nas {
                true => Request::NasTest {
                    url: NAS_AT.into(),
                    username: None,
                    password: None,
                    verify_tls: true,
                },
                false => Request::UpsTest {
                    host: UPS_AT.into(),
                    port: cfg.ups.port,
                    ups: "ups".into(),
                    username: "monitor".into(),
                    password: None,
                },
            };
            let sent = match app.with_stored_secrets(request).await.unwrap() {
                Request::NasTest { username, password, .. } => vec![username.unwrap(), password.unwrap()],
                Request::UpsTest { password, .. } => vec![password.unwrap()],
                other => panic!("{other:?}"),
            };
            assert_eq!(sent, if nas { &OLD[..2] } else { &OLD[2..] });
            assert!(reached.load(std::sync::atomic::Ordering::SeqCst));
        }
    }

    async fn reopen(dir: &Path) -> Arc<App> {
        let key = crate::keyfile::load_or_create(&paths::key_path(dir)).unwrap();
        App::open(dir, &key).await.unwrap()
    }

    /// S16: a binding that cannot be read is written again when the settings are saved with
    /// the same address, so the next start keeps the credentials.
    #[tokio::test]
    async fn an_unreadable_binding_is_written_again() {
        for name in ["bind.nas", "bind.ups"] {
            let (dir, app, cfg) = bound_app(name).await;
            save(&app, &dir, &cfg).await;
            drop(app);
            let app = reopen(&dir).await;
            assert_eq!(kept(&app), [true; 3], "{name}");
            assert_eq!(bound(&app), [0, 1].map(|i| Some(bind_target(i, &cfg))), "{name}");
            // Without the save, the start cannot tell and deletes them.
            let (dir, app, _) = bound_app(name).await;
            drop(app);
            let app = reopen(&dir).await;
            assert_ne!(kept(&app), [true; 3], "{name}");
        }
    }

    /// S16: when that binding cannot be written either, the settings are saved all the same and
    /// nothing is deleted.
    #[tokio::test]
    async fn a_binding_that_cannot_be_rewritten_does_not_fail_the_save() {
        for name in ["bind.nas", "bind.ups"] {
            let (dir, app, mut cfg) = bound_app(name).await;
            app.set_secret(TEST_BINDING_UNWRITABLE, Some(name.as_bytes())).unwrap();
            let did = enforce_bindings(&app.store(), &cfg, Some(&cfg), &[false; 2]).unwrap();
            assert_eq!(did, [(name, Outcome::RewriteFailed)]);
            cfg.ups.poll_secs = 9;
            save(&app, &dir, &cfg).await;
            assert_eq!(kept(&app), [true; 3], "{name}");
            // Still unreadable; once it can be written, the next save repairs it.
            assert!(read_secret(&app.store(), name).is_err(), "{name}");
            app.set_secret(TEST_BINDING_UNWRITABLE, None).unwrap();
            let did = enforce_bindings(&app.store(), &cfg, Some(&cfg), &[false; 2]).unwrap();
            assert_eq!(did, [(name, Outcome::Rewritten)]);
            assert!(read_secret(&app.store(), name).unwrap().is_some(), "{name}");
        }
    }

    /// S17: what is logged about deleted credentials is why they were deleted, and holds
    /// nothing of them.
    #[tokio::test]
    async fn deleted_credentials_are_logged_with_their_reason() {
        // At the start, the binding cannot be read: not "the address changed".
        let (_dir, app, mut cfg) = bound_app("bind.ups").await;
        let did = enforce_bindings(&app.store(), &cfg, None, &[false; 2]).unwrap();
        assert_eq!(did, [("bind.ups", Outcome::BindingUnreadable)]);
        assert_eq!(kept(&app), [true, true, false]);
        // At the start, the file has another address.
        cfg.nas.url = "https://10.6.6.7".into();
        let did = enforce_bindings(&app.store(), &cfg, None, &[false; 2]).unwrap();
        assert_eq!(did, [("bind.nas", Outcome::AddressChanged)]);
        assert_eq!(kept(&app), [false; 3]);
        // Saved with another address while the binding cannot be read: the address changed.
        let (_dir, app, mut cfg) = bound_app("bind.nas").await;
        let before = cfg.clone();
        cfg.nas.url = "https://10.6.6.7".into();
        let did = enforce_bindings(&app.store(), &cfg, Some(&before), &[false; 2]).unwrap();
        assert_eq!(did, [("bind.nas", Outcome::AddressChanged)]);
        // Nothing to report when all is in order.
        let (_dir, app, cfg) = bound_app("").await;
        assert_eq!(enforce_bindings(&app.store(), &cfg, None, &[false; 2]).unwrap(), []);
        assert_eq!(kept(&app), [true; 3]);

        let texts = [
            Outcome::AddressChanged,
            Outcome::BindingUnreadable,
            Outcome::Rewritten,
            Outcome::RewriteFailed,
        ]
        .map(Outcome::text);
        for (i, text) in texts.iter().enumerate() {
            assert!(texts.iter().skip(i + 1).all(|other| other != text), "{text}");
            for secret in ENTERED.into_iter().chain(["admin", "pw", "123456", "192.168", "10.6."]) {
                assert!(!text.contains(secret), "{text}");
            }
        }
    }

    /// The tokens of the channel "hook" before and after a change.
    const TOKENS: [&str; 2] = ["old-token-5d", "new-token-8e"];

    /// A webhook that notes the token of every message. It answers when it gets a permit.
    async fn fake_hook(permits: usize) -> (String, Heard, Arc<tokio::sync::Semaphore>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", l.local_addr().unwrap());
        let (heard, gate) = (Heard::default(), Arc::new(tokio::sync::Semaphore::new(permits)));
        let (notes, answer) = (heard.clone(), gate.clone());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).map(str::to_string);
                    let whole = text.split_once("\r\n\r\n").is_some_and(|(_, body)| {
                        field("Content-Length: ").is_none_or(|n| body.len() >= n.trim().parse().unwrap())
                    });
                    if whole || n == 0 {
                        let token = field("Authorization: Bearer ").unwrap_or_default();
                        notes.lock().unwrap().push(token);
                        break;
                    }
                }
                answer.acquire().await.unwrap().forget();
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
            }
        });
        (url, heard, gate)
    }

    fn hook(id: &str, url: &str) -> nlm_core::forward::Channel {
        nlm_core::forward::Channel {
            id: id.into(),
            name: id.into(),
            enabled: true,
            kind: nlm_core::forward::ChannelKind::Webhook { url: url.into() },
        }
    }

    /// The channel "hook" to `url` with the old token.
    async fn hook_app(url: &str) -> (PathBuf, Arc<App>, AppConfig) {
        let (dir, app) = app().await;
        let mut cfg = app.config().await;
        cfg.forward.channels = vec![hook("hook", url)];
        save(&app, &dir, &cfg).await;
        set_token(&app, TOKENS[0]).await;
        (dir, app, cfg)
    }

    async fn set_token(app: &App, token: &str) {
        let r = Request::SetChannelSecret {
            channel: "hook".into(),
            secret: Some(token.into()),
        };
        let r = app.handle(r, true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
    }

    /// Puts a message for `channel` into the queue.
    fn queue(app: &App, channel: &str) {
        let m = nlm_core::forward::Outgoing::test(now());
        app.store().enqueue_delivery(channel, &m, now()).unwrap();
    }

    /// Waits until `ready`; the caller checks what it waited for.
    async fn until(ready: impl Fn() -> bool) {
        for _ in 0..1000 {
            if ready() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("waited in vain");
    }

    /// Everything that sends through a saved channel gets the destination and the secret of one
    /// configuration, also when the settings change while it reads them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_destination_and_its_secret_are_read_together() {
        for reader in ["queue", "test", "draft"] {
            let (url, heard, _) = fake_hook(9).await;
            let (_dir, app, cfg) = hook_app(&url).await;
            queue(&app, "hook");
            let mut config = cfg.clone();
            config.forward.channels = vec![hook("hook", "http://127.0.0.1:9/")];
            let credentials = secrets([("hook", Some(Some(TOKENS[1])))]);
            let reached = change_between(&app, Request::SetConfigWithCredentials { config, credentials });
            let (_stop, rx) = tokio::sync::watch::channel(false);
            let r = match reader {
                "queue" => {
                    crate::forward::start(app.clone(), rx);
                    until(|| !heard.lock().unwrap().is_empty()).await;
                    Response::Ok
                }
                "test" => app.handle(Request::TestChannel("hook".into()), true).await,
                _ => {
                    let (channel, secret) = (cfg.forward.channels[0].clone(), None);
                    app.handle(Request::TestChannelDraft { channel, secret }, true).await
                }
            };
            assert!(matches!(r, Response::Ok), "{reader}: {r:?}");
            assert!(reached.load(std::sync::atomic::Ordering::SeqCst), "{reader}");
            assert_eq!(*heard.lock().unwrap(), [TOKENS[0]], "{reader}");
        }
    }

    /// The settings change while a message is on its way: the next one in the queue goes to the
    /// new destination, not to the old one with the new secret.
    #[tokio::test]
    async fn a_change_during_a_send_counts_for_the_next_message() {
        let (old_url, old_heard, old_gate) = fake_hook(0).await;
        let (new_url, new_heard, _) = fake_hook(9).await;
        let (_dir, app, mut cfg) = hook_app(&old_url).await;
        queue(&app, "hook");
        queue(&app, "hook");
        let (_stop, rx) = tokio::sync::watch::channel(false);
        crate::forward::start(app.clone(), rx);
        until(|| !old_heard.lock().unwrap().is_empty()).await;
        cfg.forward.channels = vec![hook("hook", &new_url)];
        let r = apply(&app, &cfg, &secrets([("hook", Some(Some(TOKENS[1])))])).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        old_gate.add_permits(9);
        until(|| app.store().delivery_status("hook").unwrap().sent == 2).await;
        assert_eq!(*old_heard.lock().unwrap(), [TOKENS[0]]);
        assert_eq!(*new_heard.lock().unwrap(), [TOKENS[1]]);
    }

    /// Changes of channel secrets: Some(Some) set, Some(None) clear, None keep.
    fn secrets<const N: usize>(changes: [(&str, Option<Option<&str>>); N]) -> DeviceCredentials {
        DeviceCredentials {
            channels: changes
                .map(|(id, c)| (id.to_string(), c.map(|c| c.map(String::from)).into()))
                .into(),
            ..Default::default()
        }
    }

    const PLACES: [&str; 2] = ["http://127.0.0.1:9/old", "http://127.0.0.1:9/new"];

    /// What a message to the channel would use: its URL, and its secret, if it is not held
    /// back.
    async fn channel_in_use(app: &App, id: &str) -> Option<(String, Option<String>)> {
        let (channel, secret) = crate::forward::access(app, id).await?;
        let nlm_core::forward::ChannelKind::Webhook { url } = channel.kind else {
            panic!("another kind")
        };
        Some((url, secret))
    }

    /// Several channels moved, added, removed, with and without a secret: each has its own, at
    /// once and after a restart. The devices keep theirs.
    #[tokio::test]
    async fn channels_and_their_secrets_take_effect_together() {
        let (dir, app, mut cfg) = old_app().await;
        let ids = [
            "moved",
            "moved-kept",
            "secret-only",
            "cleared",
            "removed",
            "removed-kept",
        ];
        cfg.forward.channels = ids.map(|id| hook(id, PLACES[0])).into();
        let old = ids.map(|id| format!("old-{id}"));
        let first = std::array::from_fn::<_, 6, _>(|i| (ids[i], Some(Some(old[i].as_str()))));
        let r = apply(&app, &cfg, &secrets(first)).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        for (id, old) in ids.iter().zip(&old) {
            let want = Some((PLACES[0].to_string(), Some(old.clone())));
            assert_eq!(channel_in_use(&app, id).await, want);
        }

        cfg.forward.channels = vec![
            hook("moved", PLACES[1]),
            hook("moved-kept", PLACES[1]),
            hook("secret-only", PLACES[0]),
            hook("cleared", PLACES[0]),
            hook("added", PLACES[1]),
            hook("added-without", PLACES[1]),
        ];
        let change = secrets([
            ("moved", Some(Some("new-moved"))),
            ("moved-kept", None),
            ("secret-only", Some(Some("new-secret-only"))),
            ("cleared", Some(None)),
            ("removed", Some(None)),
            ("added", Some(Some("new-added"))),
        ]);
        let r = apply(&app, &cfg, &change).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        let check = async |app: &App| {
            for (id, url, secret) in [
                ("moved", PLACES[1], "new-moved"),
                // As before: an administrator who does not enter it again takes it along.
                ("moved-kept", PLACES[1], "old-moved-kept"),
                ("secret-only", PLACES[0], "new-secret-only"),
                ("cleared", PLACES[0], ""),
                ("added", PLACES[1], "new-added"),
                ("added-without", PLACES[1], ""),
            ] {
                let want = Some((url.to_string(), Some(secret.to_string())));
                assert_eq!(channel_in_use(app, id).await, want, "{id}");
            }
            assert_eq!(app.secret("forward.removed"), None);
            // As before: only deleted when the request says so.
            assert_eq!(
                app.secret("forward.removed-kept").as_deref(),
                Some(&b"old-removed-kept"[..])
            );
            assert_eq!(in_use(app).await, (owned([NAS_AT, UPS_AT]), owned(OLD)));
        };
        check(&app).await;
        drop(app);
        let app = reopen(&dir).await;
        check(&app).await;
    }

    /// Refused for whatever reason, or the file cannot be written: the channels keep their
    /// destinations and secrets, and none is held back.
    #[tokio::test]
    async fn refused_settings_change_no_channel_secret() {
        type Spoil = fn(&mut AppConfig, &mut DeviceCredentials);
        let cases: [(&str, ErrorCode, Spoil); 7] = [
            ("not elevated", ErrorCode::Forbidden, |_, _| ()),
            ("file", ErrorCode::Internal, |_, _| ()),
            ("channel", ErrorCode::BadRequest, |c, _| {
                c.forward.channels[0] = hook("hook", "nowhere")
            }),
            ("ups", ErrorCode::BadRequest, |c, _| {
                c.ups.enabled = true;
                c.ups.ups_name.clear();
            }),
            ("id", ErrorCode::BadRequest, |_, d| {
                d.channels.insert("bind.nas".into(), SecretChange::Clear);
            }),
            ("control character", ErrorCode::BadRequest, |_, d| {
                d.channels
                    .insert("other".into(), SecretChange::Set("secret-1\r\n".into()));
            }),
            ("length", ErrorCode::BadRequest, |_, d| {
                d.channels
                    .insert("other".into(), SecretChange::Set("secret-1".repeat(300)));
            }),
        ];
        for (name, want, spoil) in cases {
            let (dir, app, before) = hook_app(PLACES[0]).await;
            let file = paths::config_path(&dir);
            let bytes = std::fs::read(&file).unwrap();
            let mut config = before.clone();
            config.forward.channels = vec![hook("hook", PLACES[1]), hook("added", PLACES[1])];
            let mut credentials = secrets([("hook", Some(Some(TOKENS[1]))), ("added", Some(Some("secret-2")))]);
            spoil(&mut config, &mut credentials);
            if name == "file" {
                std::fs::write(file.with_extension(TEST_UNWRITABLE), b"").unwrap();
            }
            let request = Request::SetConfigWithCredentials { config, credentials };
            let r = app.handle(request, name != "not elevated").await;
            let Response::Error { code, message } = r else {
                panic!("{name}: {r:?}")
            };
            assert_eq!(code, want, "{name}");
            for value in TOKENS.into_iter().chain(["secret-"]) {
                assert!(!message.contains(value), "{name}: {message}");
            }
            assert_eq!(app.config().await, before, "{name}");
            assert_eq!(std::fs::read(&file).unwrap(), bytes, "{name}");
            let kept = Some((PLACES[0].to_string(), Some(TOKENS[0].to_string())));
            assert_eq!(channel_in_use(&app, "hook").await, kept, "{name}");
            assert_eq!(app.secret("forward.added"), None, "{name}");
            for id in ["hook", "added"] {
                assert_eq!(app.secret(&crate::forward::waiting_name(id)), None, "{name}");
            }
        }
    }

    /// The channel has the secret entered for its destination, or is held back until it is
    /// entered: never another one, and never sent to without it.
    async fn assert_channel_paired(app: &App, moved: bool, step: &str) {
        let (url, secret) = channel_in_use(app, "hook").await.unwrap();
        let ok = match secret.as_deref() {
            None => true,
            Some(s) if s == TOKENS[0] => url == PLACES[0],
            // At the old destination, new ones are fine only where that is the one entered.
            Some(s) if s == TOKENS[1] => (url == PLACES[1]) == moved,
            Some(_) => false,
        };
        assert!(ok, "{step}: {secret:?} at {url}");
    }

    /// Every write to the database fails, or is where the service stops, one after the other,
    /// also when the file cannot be written: the request says so; before and after a restart no
    /// secret is paired with a destination it was not entered for, and entering it again works.
    #[tokio::test]
    async fn an_interrupted_change_never_mixes_destinations_and_secrets() {
        let change = secrets([("hook", Some(Some(TOKENS[1]))), ("other", Some(None))]);
        for (moved, file, once) in [
            (true, true, false),
            (true, true, true),
            (false, true, false),
            (false, true, true),
            (true, false, false),
            (true, false, true),
        ] {
            for k in 0.. {
                let step = format!("moved: {moved}, file: {file}, once: {once}, step {k}");
                let (dir, app, before) = hook_app(PLACES[0]).await;
                let mut cfg = before.clone();
                cfg.forward.channels = vec![hook("hook", PLACES[usize::from(moved)]), hook("other", PLACES[0])];
                let unwritable = paths::config_path(&dir).with_extension(TEST_UNWRITABLE);
                if !file {
                    std::fs::write(&unwritable, b"").unwrap();
                }
                let fail = format!("{k}{}", if once { "!" } else { "" });
                app.set_secret(TEST_WRITES_LEFT, Some(fail.as_bytes())).unwrap();
                let r = apply(&app, &cfg, &change).await;
                let reached = app.secret(TEST_WRITES_LEFT).is_none_or(|v| v == b"0");
                app.set_secret(TEST_WRITES_LEFT, None).unwrap();
                if matches!(r, Response::Ok) {
                    assert!(file && k >= 7, "{step}");
                    break;
                }
                let Response::Error { code, message } = r else {
                    panic!("{step}: {r:?}")
                };
                assert_eq!(code, ErrorCode::Internal, "{step}");
                for value in TOKENS {
                    assert!(!message.contains(value), "{step}: {message}");
                }
                // The settings in effect are those in the file.
                let now = app.config().await;
                assert!(now == before || (file && now == cfg), "{step}");
                assert_eq!(load_config(&paths::config_path(&dir)).unwrap(), now, "{step}");
                assert_channel_paired(&app, moved, &step).await;
                if channel_in_use(&app, "hook").await.unwrap().1.is_none() {
                    assert!(message.contains("enter them again"), "{step}: {message}");
                }
                drop(app);
                let app = reopen(&dir).await;
                assert_eq!(app.config().await, now, "{step}");
                assert_channel_paired(&app, moved, &step).await;
                if !file {
                    std::fs::remove_file(&unwritable).unwrap();
                }
                let r = apply(&app, &cfg, &change).await;
                assert!(matches!(r, Response::Ok), "{step}: {r:?}");
                let want = (PLACES[usize::from(moved)].to_string(), Some(TOKENS[1].to_string()));
                assert_eq!(channel_in_use(&app, "hook").await, Some(want), "{step}");
                assert_eq!(
                    channel_in_use(&app, "other").await.unwrap().1.as_deref(),
                    Some(""),
                    "{step}"
                );
                if !file && !reached {
                    assert!(k >= 4, "{step}");
                    break;
                }
            }
        }
    }

    /// The new secret could not be stored: what is in the queue stays there without being sent
    /// or given up, until the secret is entered again, in either way.
    #[tokio::test]
    async fn messages_wait_for_a_lost_secret() {
        for alone in [false, true] {
            let (old_url, old_heard, _) = fake_hook(9).await;
            let (new_url, new_heard, _) = fake_hook(9).await;
            let (dir, app, mut cfg) = hook_app(&old_url).await;
            cfg.forward.channels = vec![hook("hook", &new_url)];
            let change = secrets([("hook", Some(Some(TOKENS[1])))]);
            // Marked and deleted; then nothing can be written.
            app.set_secret(TEST_WRITES_LEFT, Some(b"2")).unwrap();
            let r = apply(&app, &cfg, &change).await;
            assert!(
                matches!(&r, Response::Error { message, .. } if message.contains("enter them again")),
                "{r:?}"
            );
            app.set_secret(TEST_WRITES_LEFT, None).unwrap();
            drop(app);
            let app = reopen(&dir).await;
            // More often than a failing message is tried, all told.
            for _ in 0..12 {
                queue(&app, "hook");
            }
            let (_stop, rx) = tokio::sync::watch::channel(false);
            app.attach_forward(crate::forward::start(app.clone(), rx));
            until(|| app.store().due_deliveries(now(), 99).unwrap().is_empty()).await;
            let st = app.store().delivery_status("hook").unwrap();
            assert_eq!((st.pending, st.failed, st.sent), (12, 0, 0), "{st:?}");
            let waiting = app.store().due_deliveries(now() + 3600, 99).unwrap();
            assert!(waiting.iter().all(|d| d.attempts == 0));
            for r in [
                Request::TestChannel("hook".into()),
                Request::TestChannelDraft {
                    channel: hook("hook", &new_url),
                    secret: None,
                },
            ] {
                let r = app.handle(r, true).await;
                assert!(
                    matches!(&r, Response::Error { message, .. } if message.contains("again")),
                    "{r:?}"
                );
            }
            assert!(old_heard.lock().unwrap().is_empty() && new_heard.lock().unwrap().is_empty());

            if alone {
                set_token(&app, TOKENS[1]).await;
            } else {
                let r = apply(&app, &cfg, &change).await;
                assert!(matches!(r, Response::Ok), "{r:?}");
            }
            for d in &waiting[..3] {
                app.store().delivery_defer(d.id, now()).unwrap();
            }
            app.forward().unwrap().nudge();
            until(|| app.store().delivery_status("hook").unwrap().sent == 3).await;
            assert_eq!(*new_heard.lock().unwrap(), [TOKENS[1]; 3]);
            assert!(old_heard.lock().unwrap().is_empty());
        }
    }

    /// A secret that cannot be read is not a missing one: nothing is sent without it.
    #[tokio::test]
    async fn an_unreadable_channel_secret_holds_the_channel_back() {
        let (_dir, app, _) = hook_app(PLACES[0]).await;
        app.set_secret(TEST_UNREADABLE, Some(b"forward.hook")).unwrap();
        assert_eq!(channel_in_use(&app, "hook").await, Some((PLACES[0].into(), None)));
    }

    /// The secret was lost, or cannot be read, and the next try fails before anything is saved:
    /// the channel goes on waiting, it is not taken for one without a secret.
    #[tokio::test]
    async fn a_failed_try_does_not_end_the_wait() {
        for unreadable in [false, true] {
            let (dir, app, cfg) = hook_app(PLACES[0]).await;
            let change = secrets([("hook", Some(Some(TOKENS[1])))]);
            if unreadable {
                app.set_secret(TEST_UNREADABLE, Some(b"forward.hook")).unwrap();
            } else {
                app.set_secret(TEST_WRITES_LEFT, Some(b"2")).unwrap();
                let r = apply(&app, &cfg, &change).await;
                assert!(matches!(r, Response::Error { .. }), "{r:?}");
                app.set_secret(TEST_WRITES_LEFT, None).unwrap();
            }
            let unwritable = paths::config_path(&dir).with_extension(TEST_UNWRITABLE);
            std::fs::write(&unwritable, b"").unwrap();
            let r = apply(&app, &cfg, &change).await;
            let Response::Error { message, .. } = r else {
                panic!("{r:?}")
            };
            // Deleted although nobody knows what it was: that is a loss, too.
            assert!(!unreadable || message.contains("enter them again"), "{message}");
            app.set_secret(TEST_UNREADABLE, None).unwrap();
            assert_eq!(channel_in_use(&app, "hook").await, Some((PLACES[0].into(), None)));
            std::fs::remove_file(&unwritable).unwrap();
            let r = apply(&app, &cfg, &change).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            let want = Some((PLACES[0].to_string(), Some(TOKENS[1].to_string())));
            assert_eq!(channel_in_use(&app, "hook").await, want);
        }
    }

    /// The last error of each channel, as every user may read it.
    async fn channel_errors(app: &App) -> Vec<Option<String>> {
        let r = app.handle(Request::ForwardStatus, false).await;
        let Response::Forward(st) = r else { panic!("{r:?}") };
        st.channels.into_iter().map(|c| c.last_error).collect()
    }

    /// The status says that a channel waits for its secret and what to do, also after a restart
    /// and as long as it waits. A channel that never had one shows nothing.
    #[tokio::test]
    async fn the_status_tells_what_a_waiting_channel_needs() {
        for clear in [false, true] {
            let (dir, app, mut cfg) = hook_app(PLACES[0]).await;
            cfg.forward.channels.push(hook("never", PLACES[0]));
            cfg.forward.channels.push(nlm_core::forward::Channel {
                kind: nlm_core::forward::ChannelKind::Telegram { chat_id: "1".into() },
                ..hook("never-required", "")
            });
            save(&app, &dir, &cfg).await;
            assert_eq!(channel_errors(&app).await, [None, None, None]);
            app.set_secret(TEST_WRITES_LEFT, Some(b"2")).unwrap();
            let r = apply(&app, &cfg, &secrets([("hook", Some(Some(TOKENS[1])))])).await;
            assert!(matches!(r, Response::Error { .. }), "{r:?}");
            app.set_secret(TEST_WRITES_LEFT, None).unwrap();
            let check = async |app: &App| {
                let errors = channel_errors(app).await;
                let shown = errors[0].as_deref().unwrap();
                assert!(shown.contains("enter it again"), "{shown}");
                assert!(TOKENS.iter().all(|t| !shown.contains(t)), "{shown}");
                assert_eq!(errors[1..], [None, None]);
            };
            check(&app).await;
            drop(app);
            let app = reopen(&dir).await;
            check(&app).await;
            // Only computed: the queue has no error.
            assert_eq!(app.store().delivery_status("hook").unwrap().last_error, None);
            let r = Request::SetChannelSecret {
                channel: "hook".into(),
                secret: (!clear).then(|| TOKENS[1].into()),
            };
            let r = app.handle(r, true).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            assert_eq!(channel_errors(&app).await, [None, None, None]);
            app.set_secret(TEST_UNREADABLE, Some(b"forward.hook")).unwrap();
            check(&app).await;
        }
    }

    /// F1: a draft with the id of a saved channel but another destination does not get the
    /// stored secret, whether the channel needs one or not. The rule is the same for everyone;
    /// an administrator sends here because others may not test against this PC at all.
    #[tokio::test]
    async fn a_draft_for_another_destination_gets_no_stored_secret() {
        use nlm_core::forward::ChannelKind;
        let (saved_url, saved_heard, _) = fake_hook(9).await;
        let (other_url, other_heard, _) = fake_hook(9).await;
        let (_dir, app, mut cfg) = hook_app(&saved_url).await;
        // Anything that connects here has passed the check.
        let mail = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let email = |port: u16| nlm_core::forward::Channel {
            kind: ChannelKind::Email {
                host: "127.0.0.1".into(),
                port,
                security: nlm_core::config::SmtpSecurity::None,
                username: "monitor".into(),
                from: "a@example.com".into(),
                to: vec!["b@example.com".into()],
                verify_tls: true,
            },
            ..hook("mail", "")
        };
        cfg.forward.channels.push(email(9));
        let r = apply(&app, &cfg, &secrets([("mail", Some(Some("mail-pass-6f")))])).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        let test = |channel| Request::TestChannelDraft { channel, secret: None };

        // Optional: sent without it.
        let r = app.handle(test(hook("hook", &other_url)), true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        assert_eq!(*other_heard.lock().unwrap(), [""]);
        // The saved destination gets it.
        let r = app.handle(test(hook("hook", &saved_url)), true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        assert_eq!(*saved_heard.lock().unwrap(), [TOKENS[0]]);

        // Required: not sent at all.
        let channel = email(mail.local_addr().unwrap().port());
        let connected = tokio::spawn(async move { mail.accept().await.is_ok() });
        let r = app.handle(test(channel.clone()), true).await;
        assert!(
            matches!(&r, Response::Error { message, .. } if message.starts_with("type the password")),
            "{r:?}"
        );
        for channel in [channel, hook("hook", &other_url)] {
            let r = app.handle(test(channel), false).await;
            assert!(
                matches!(
                    r,
                    Response::Error {
                        code: ErrorCode::Forbidden,
                        ..
                    }
                ),
                "{r:?}"
            );
        }
        assert!(!connected.is_finished());
        connected.abort();
        assert_eq!(other_heard.lock().unwrap().len(), 1);
    }

    /// One write fails, whichever it is: at most the channel it was for is left without its
    /// secret. The others get their new ones, or, when nothing could be saved, the old ones
    /// back.
    #[tokio::test]
    async fn one_channel_that_fails_does_not_keep_the_others_from_theirs() {
        let ids = ["a", "b", "c"];
        let all = |s: &'static str| secrets(ids.map(|id| (id, Some(Some(s)))));
        for file in [true, false] {
            let mut lost = std::collections::BTreeSet::new();
            for k in 0.. {
                let step = format!("file: {file}, step {k}");
                let (dir, app, mut cfg) = hook_app(PLACES[0]).await;
                cfg.forward.channels = ids.map(|id| hook(id, PLACES[0])).into();
                let r = apply(&app, &cfg, &all(TOKENS[0])).await;
                assert!(matches!(r, Response::Ok), "{r:?}");
                if !file {
                    std::fs::write(paths::config_path(&dir).with_extension(TEST_UNWRITABLE), b"").unwrap();
                }
                cfg.forward.channels = ids.map(|id| hook(id, PLACES[1])).into();
                app.set_secret(TEST_WRITES_LEFT, Some(format!("{k}!").as_bytes()))
                    .unwrap();
                let _ = apply(&app, &cfg, &all(TOKENS[1])).await;
                let failed = app.secret(TEST_WRITES_LEFT).is_none();
                app.set_secret(TEST_WRITES_LEFT, None).unwrap();
                let saved = usize::from(app.config().await == cfg);
                let mut without = Vec::new();
                for id in ids {
                    let (url, secret) = channel_in_use(&app, id).await.unwrap();
                    assert_eq!(url, PLACES[saved], "{step}");
                    match secret.as_deref() {
                        None => without.push(id),
                        s => assert_eq!(s, Some(TOKENS[saved]), "{step}: {id}"),
                    }
                }
                assert!(without.len() <= 1, "{step}: {without:?}");
                lost.extend(without);
                if !failed {
                    break;
                }
            }
            // It did happen, to each of them.
            assert_eq!(lost, ids.into(), "file: {file}");
        }
    }

    /// Cleared after it was lost: the channel works without a secret, nothing waits any more.
    #[tokio::test]
    async fn clearing_a_lost_secret_ends_the_wait() {
        let (_dir, app, cfg) = hook_app(PLACES[0]).await;
        app.set_secret(TEST_WRITES_LEFT, Some(b"2")).unwrap();
        let r = apply(&app, &cfg, &secrets([("hook", Some(Some(TOKENS[1])))])).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        app.set_secret(TEST_WRITES_LEFT, None).unwrap();
        assert_eq!(channel_in_use(&app, "hook").await.unwrap().1, None);
        let clear = Request::SetChannelSecret {
            channel: "hook".into(),
            secret: None,
        };
        let r = app.handle(clear, true).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        assert_eq!(channel_in_use(&app, "hook").await.unwrap().1.as_deref(), Some(""));
    }

    /// `nlm-cli forward secret` waits for a change of the settings: in the middle of one, its
    /// secret would be taken for the one of the other destination.
    #[tokio::test]
    async fn a_secret_set_alone_waits_for_a_change_of_the_settings() {
        let (_dir, app, _) = hook_app(PLACES[0]).await;
        let running = app.config_write.lock().await;
        let set = set_token(&app, TOKENS[1]);
        tokio::pin!(set);
        let early = tokio::time::timeout(std::time::Duration::from_millis(100), &mut set).await;
        assert!(early.is_err());
        assert_eq!(
            channel_in_use(&app, "hook").await.unwrap().1.as_deref(),
            Some(TOKENS[0])
        );
        drop(running);
        set.await;
        assert_eq!(
            channel_in_use(&app, "hook").await.unwrap().1.as_deref(),
            Some(TOKENS[1])
        );
    }

    /// The channel changes its place again and again while messages are sent: every message has
    /// the token of the place it arrives at.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_destination_gets_the_secret_of_the_other() {
        let places = [fake_hook(1000).await, fake_hook(1000).await];
        let (_dir, app, mut cfg) = hook_app(&places[0].0).await;
        let (_stop, rx) = tokio::sync::watch::channel(false);
        app.attach_forward(crate::forward::start(app.clone(), rx));
        for round in 1..=8 {
            // Few enough for the limit per minute.
            queue(&app, "hook");
            queue(&app, "hook");
            app.forward().unwrap().nudge();
            cfg.forward.channels = vec![hook("hook", &places[round % 2].0)];
            let r = apply(&app, &cfg, &secrets([("hook", Some(Some(TOKENS[round % 2])))])).await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            until(|| app.store().delivery_status("hook").unwrap().sent == 2 * round as u64).await;
        }
        for ((_, heard, _), token) in places.iter().zip(TOKENS) {
            assert!(heard.lock().unwrap().iter().all(|t| t == token));
        }
        let st = app.store().delivery_status("hook").unwrap();
        assert_eq!((st.pending, st.failed), (0, 0), "{st:?}");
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

    /// Whatever was received, the list fits a frame with every notification in it: long
    /// bodies are cut and marked, one alone comes whole.
    #[tokio::test]
    async fn a_list_of_long_notifications_can_be_sent() {
        use nlm_core::notification::MAX_BODY_CHARS;
        let (dir, app) = app().await;
        // Escaped in JSON, three bytes a character, four bytes a character.
        for i in 0..240_i64 {
            let c = ["\"", "字", "\u{1F4BE}"][i as usize % 3];
            let n = NewNotification {
                source: Source::Smtp,
                origin: "nas".into(),
                severity: Severity::Info,
                title: format!("mail {i}"),
                body: c.repeat(MAX_BODY_CHARS),
                tags: vec![],
                raw: None,
                // As long as a sender likes (a Message-ID).
                dedupe_key: Some(format!("smtp:{i}:{}", "\u{1}".repeat(100_000))),
                received_at: now(),
            };
            app.store().insert_notification(n, 60).unwrap();
        }
        let q = Query {
            limit: 300,
            ..Default::default()
        };
        let asked = std::time::Instant::now();
        let list = app.handle(Request::List(q), false).await;
        assert!(
            asked.elapsed() < std::time::Duration::from_secs(60),
            "{:?}",
            asked.elapsed()
        );
        let size = serde_json::to_vec(&list).unwrap().len();
        assert!(size < nlm_ipc::MAX_FRAME, "{size}");
        let Response::Notifications(list) = list else { panic!() };
        assert_eq!(list.len(), 240, "every one is listed");
        let Response::Notification(Some(n)) = app.handle(Request::Get { id: list[0].id }, false).await else {
            panic!()
        };
        assert_eq!(n.body.chars().count(), MAX_BODY_CHARS);
        // Tens of megabytes.
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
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

    /// The request as the service gets it: serialized by the client and parsed again.
    fn snmp_passwords(auth: SecretChange, privacy: SecretChange) -> Request {
        let body = Request::SetSnmpPasswords(SnmpPasswords { auth, privacy });
        let frame = serde_json::to_vec(&nlm_ipc::ClientFrame { id: 1, body }).unwrap();
        serde_json::from_slice::<nlm_ipc::ClientFrame>(&frame).unwrap().body
    }

    fn snmp_stored(app: &App) -> [Option<String>; 2] {
        [crate::snmp::SECRET_V3_AUTH, crate::snmp::SECRET_V3_PRIV]
            .map(|name| app.secret(name).map(|v| String::from_utf8(v).unwrap()))
    }

    /// Each SNMPv3 password is kept, deleted or replaced on its own; a request that is refused
    /// changes neither.
    #[tokio::test]
    async fn snmp_passwords_are_cleared() {
        let set = |v: &str| SecretChange::Set(v.into());
        let (_dir, app) = app().await;
        let old = ["old-auth-1", "old-priv-1"];
        let changes = [
            (SecretChange::Keep, None),
            (SecretChange::Clear, Some(None)),
            (set("new-pass-1"), Some(Some("new-pass-1"))),
        ];
        for (auth, auth_after) in &changes {
            for (privacy, priv_after) in &changes {
                let r = app.handle(snmp_passwords(set(old[0]), set(old[1])), true).await;
                assert!(matches!(r, Response::Ok), "{r:?}");
                assert_eq!(snmp_stored(&app), old.map(|v| Some(v.to_string())));
                let r = app.handle(snmp_passwords(auth.clone(), privacy.clone()), true).await;
                assert!(matches!(r, Response::Ok), "{r:?}");
                let want = [auth_after.unwrap_or(Some(old[0])), priv_after.unwrap_or(Some(old[1]))];
                assert_eq!(
                    snmp_stored(&app),
                    want.map(|v| v.map(str::to_string)),
                    "{auth:?} {privacy:?}"
                );
            }
        }

        app.handle(snmp_passwords(set(old[0]), set(old[1])), true).await;
        for (auth, privacy, elevated) in [
            (set("short-7"), SecretChange::Clear, true),
            (SecretChange::Clear, set("short-7"), true),
            // Not the word for clearing: a password, and too short.
            (set("clear"), SecretChange::Keep, true),
            (set(""), SecretChange::Keep, true),
            (SecretChange::Clear, SecretChange::Clear, false),
        ] {
            let r = app.handle(snmp_passwords(auth, privacy), elevated).await;
            let Response::Error { code, message } = r else {
                panic!("{r:?}")
            };
            let want = if elevated {
                ErrorCode::BadRequest
            } else {
                ErrorCode::Forbidden
            };
            assert_eq!(code, want);
            assert!(!message.contains("short-7"), "{message}");
            assert_eq!(snmp_stored(&app), old.map(|v| Some(v.to_string())));
        }
        // Clearing what is not stored is not an error.
        for _ in 0..2 {
            let r = app
                .handle(snmp_passwords(SecretChange::Clear, SecretChange::Clear), true)
                .await;
            assert!(matches!(r, Response::Ok), "{r:?}");
            assert_eq!(snmp_stored(&app), [None, None]);
        }
    }

    /// The running receiver refuses the old password as soon as it is cleared, without waiting
    /// for its regular check (5 s), and its status says that none is stored.
    #[tokio::test]
    async fn the_snmp_receiver_drops_a_cleared_password_at_once() {
        use nlm_core::usm::{self, AuthProtocol, PrivProtocol};
        use std::time::Duration;
        let (_dir, app) = app().await;
        let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = free.local_addr().unwrap();
        drop(free);
        {
            let mut c = app.config.write().await;
            c.network.mode = nlm_core::config::NetworkMode::ManagedOnly;
            c.network.interface_id = Some("{test}".into());
            c.network.host_address = std::net::Ipv4Addr::LOCALHOST;
            c.senders.allow_local = true;
            c.snmp.enabled = true;
            c.snmp.port = addr.port();
            c.snmp.v3.user = "qnap".into();
            c.snmp.v3.auth = AuthProtocol::Sha;
            c.snmp.v3.privacy = PrivProtocol::Aes;
        }
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let h = crate::snmp::start(app.clone(), rx);
        app.attach_snmp(h.clone());
        let until = |what: &'static str, ok: Box<dyn Fn(&nlm_core::smtp::SyslogStatus) -> bool>| {
            let h = h.clone();
            async move {
                for _ in 0..100 {
                    if ok(&h.status()) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                panic!("{what}: {:?}", h.status());
            }
        };
        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let send = |time: u32| {
            let pdu = nlm_core::snmp::trap_pdu(
                &[1, 3, 6, 1, 4, 1, 24681, 2, 0, 2],
                &[(vec![1, 3, 6, 1, 4, 1, 24681, 1], format!("trap {time}"))],
                false,
            );
            let c = usm::Credentials {
                user: "qnap",
                auth: AuthProtocol::Sha,
                auth_password: "authpass1",
                privacy: PrivProtocol::Aes,
                priv_password: "privpass1",
            };
            let trap = usm::build_trap(
                &c,
                b"\x80\0\x60\x69\x04test",
                1,
                time,
                u64::from(time).to_be_bytes(),
                &pdu,
            );
            let client = &client;
            async move { client.send_to(&trap, addr).await.unwrap() }
        };
        let shown = |auth, privacy| -> Box<dyn Fn(&nlm_core::smtp::SyslogStatus) -> bool> {
            Box::new(move |s| {
                s.listen.is_some()
                    && s.v3
                        .as_ref()
                        .is_some_and(|v| (v.auth_set, v.priv_set) == (auth, privacy))
            })
        };
        let set = |v: &str| SecretChange::Set(v.into());
        until("started", shown(false, false)).await;
        let clear = [
            (SecretChange::Keep, SecretChange::Clear, (true, false)),
            (SecretChange::Clear, SecretChange::Keep, (false, true)),
            (SecretChange::Clear, SecretChange::Clear, (false, false)),
        ];
        for (n, (auth, privacy, left)) in clear.into_iter().enumerate() {
            let n = n as u32;
            app.handle(snmp_passwords(set("authpass1"), set("privpass1")), true)
                .await;
            until("set", shown(true, true)).await;
            send(10 + 2 * n).await;
            until("accepted", Box::new(move |s| s.received == u64::from(n) + 1)).await;
            app.handle(snmp_passwords(auth, privacy), true).await;
            until("cleared", shown(left.0, left.1)).await;
            send(11 + 2 * n).await;
            until("refused", Box::new(move |s| s.refused == u64::from(n) + 1)).await;
            assert_eq!(h.status().received, u64::from(n) + 1);
        }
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
