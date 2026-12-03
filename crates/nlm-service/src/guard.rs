//! Network protection on the direct link: the ARP watch, pinned neighbors, and reports of
//! what the DHCP server and the receivers noticed (docs/security-review.zh-TW.md, 網路防護).
//!
//! Other parts report through [`found`] and the counters (any thread); this task turns
//! findings into notifications (each finding at most once per period), keeps the status for
//! the control center, and every few seconds compares the link's neighbor table with the
//! DHCP settings and keeps the pinned entries in line with the settings.

use crate::app::App;
use crate::now;
use log::{info, warn};
use nlm_core::config::{AppConfig, NetworkMode};
use nlm_core::guard::{inspect, mac_key, Finding, GuardConfig, GuardStatus, Throttle};
use nlm_core::notification::{NewNotification, Severity, Source};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::watch;

const EVERY: Duration = Duration::from_secs(10);
/// Spoofing and rogue servers: again after an hour; the rest after six.
const SERIOUS_EVERY: i64 = 3600;
const OTHER_EVERY: i64 = 6 * 3600;
/// The neighbor entries this service pinned (JSON of `Vec<(u32, Ipv4Addr, String)>`), in
/// the data folder: uninstall removes them without opening the database.
const PINS_FILE: &str = "guard-pins.json";

static CONFIG: RwLock<Option<GuardConfig>> = RwLock::new(None);
static QUEUE: Mutex<Vec<Finding>> = Mutex::new(Vec::new());
static DHCP_DROPPED: AtomicU64 = AtomicU64::new(0);
static CONN_REFUSED: AtomicU64 = AtomicU64::new(0);
/// The direct link's adapter index (0: not known / not managed), for ARP resolution.
static LINK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The direct link's adapter, as last seen by the guard task.
pub fn link() -> Option<u32> {
    Some(LINK.load(Ordering::Relaxed)).filter(|i| *i != 0)
}

/// The protection settings in force (defaults until the service has read its configuration).
pub fn config() -> GuardConfig {
    CONFIG.read().unwrap_or_else(|p| p.into_inner()).unwrap_or_default()
}

pub fn set_config(c: GuardConfig) {
    *CONFIG.write().unwrap_or_else(|p| p.into_inner()) = Some(c);
}

/// Something worth reporting (from any thread).
pub fn found(f: Finding) {
    let mut q = QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    if q.len() < 256 {
        q.push(f);
    }
}

#[cfg(test)]
pub fn queue_for_tests() -> std::sync::MutexGuard<'static, Vec<Finding>> {
    QUEUE.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn dhcp_dropped() {
    DHCP_DROPPED.fetch_add(1, Ordering::Relaxed);
}

pub fn connection_refused() {
    CONN_REFUSED.fetch_add(1, Ordering::Relaxed);
}

#[derive(Clone, Default)]
pub struct GuardHandle {
    status: Arc<Mutex<GuardStatus>>,
}

impl GuardHandle {
    pub fn status(&self) -> GuardStatus {
        let mut s = self.status.lock().unwrap_or_else(|p| p.into_inner()).clone();
        s.dhcp_dropped = DHCP_DROPPED.load(Ordering::Relaxed);
        s.connections_refused = CONN_REFUSED.load(Ordering::Relaxed);
        s
    }
}

/// The direct link's adapter index, while the link is managed.
fn link_index(cfg: &AppConfig) -> Option<u32> {
    if !matches!(cfg.network.mode, NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat) {
        return None;
    }
    let id = cfg.network.interface_id.as_deref()?;
    nlm_netcfg::adapters()
        .ok()?
        .into_iter()
        .find(|a| a.guid.eq_ignore_ascii_case(id))
        .map(|a| a.if_index)
}

type Pins = Vec<(u32, Ipv4Addr, String)>;

fn stored_pins(dir: &Path) -> Pins {
    std::fs::read(dir.join(PINS_FILE))
        .ok()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default()
}

fn save_pins(dir: &Path, pins: &Pins) {
    let path = dir.join(PINS_FILE);
    if pins.is_empty() {
        let _ = std::fs::remove_file(path);
    } else if let Ok(j) = serde_json::to_vec(pins) {
        let _ = std::fs::write(path, j);
    }
}

/// Removes every neighbor entry this service pinned (uninstall).
pub fn unpin_all(dir: &Path) -> Vec<String> {
    let mut errors = Vec::new();
    let mut left = Pins::new();
    for (idx, ip, mac) in stored_pins(dir) {
        if let Err(e) = nlm_netcfg::unpin_neighbor(idx, ip) {
            errors.push(e);
            left.push((idx, ip, mac));
        }
    }
    save_pins(dir, &left);
    errors
}

/// Pinned entries as the settings want them; returns the pinned list or the last error.
fn sync_pins(dir: &Path, want: &Pins) -> Result<Pins, String> {
    let had = stored_pins(dir);
    let mut now = Pins::new();
    let mut err = None;
    for p in &had {
        if !want.contains(p) {
            if let Err(e) = nlm_netcfg::unpin_neighbor(p.0, p.1) {
                err = Some(e);
                now.push(p.clone());
            }
        }
    }
    // (Re)pinned every round: a permanent entry may not survive an adapter reset.
    for p in want {
        let present = nlm_netcfg::neighbors_on(p.0)
            .map(|n| n.iter().any(|x| x.ip == p.1 && mac_key(&x.mac) == mac_key(&p.2)))
            .unwrap_or(false);
        if present && had.contains(p) {
            now.push(p.clone());
            continue;
        }
        match nlm_netcfg::pin_neighbor(p.0, p.1, &p.2) {
            Ok(()) => {
                if !had.contains(p) {
                    info!("guard: pinned {} -> {}", p.1, p.2);
                }
                now.push(p.clone());
            }
            Err(e) => err = Some(e),
        }
    }
    save_pins(dir, &now);
    match err {
        Some(e) => Err(e),
        None => Ok(now),
    }
}

async fn report(app: &App, h: &GuardHandle, throttle: &mut Throttle, f: Finding) {
    let t = now();
    let every = if f.serious() { SERIOUS_EVERY } else { OTHER_EVERY };
    if !throttle.due(&f.key(), t, every) {
        return;
    }
    warn!("guard: {f:?}");
    let (title, body) = f.describe();
    let n = NewNotification {
        source: Source::System,
        origin: "NasLanManager（網路防護）".into(),
        severity: if f.serious() {
            Severity::Error
        } else {
            Severity::Warning
        },
        title,
        body,
        tags: vec!["security".into(), "guard".into()],
        raw: None,
        dedupe_key: Some(format!("guard:{}", f.key())),
        received_at: t,
    };
    h.status.lock().unwrap_or_else(|p| p.into_inner()).record(t, f);
    if let Err(e) = app.ingest(n.clamp()).await {
        warn!("guard: reporting failed: {e}");
    }
}

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> GuardHandle {
    let h = GuardHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut throttle = Throttle::default();
        loop {
            let cfg = app.config().await;
            set_config(cfg.guard);
            let queued: Vec<Finding> = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|p| p.into_inner()));
            for f in queued {
                report(&app, &h, &mut throttle, f).await;
            }
            let (dir, cfg2) = (app.data_dir().to_path_buf(), cfg.clone());
            let leases: Vec<String> = app
                .dhcp()
                .map(|d| d.status().leases.into_iter().map(|l| l.mac).collect())
                .unwrap_or_default();
            // Win32 calls (and ARP) block: off the async threads.
            let work = tokio::task::spawn_blocking(move || {
                let idx = link_index(&cfg2);
                LINK.store(idx.unwrap_or(0), Ordering::Relaxed);
                let fixed: Vec<(Ipv4Addr, String)> = cfg2
                    .network
                    .dhcp
                    .reservations
                    .iter()
                    .map(|r| (r.ip, r.mac.clone()))
                    .collect();
                let want: Pins = match (idx, cfg2.guard.arp_pin) {
                    (Some(i), true) => fixed.iter().map(|(ip, mac)| (i, *ip, mac.clone())).collect(),
                    _ => Pins::new(),
                };
                let pins = sync_pins(&dir, &want);
                let findings = match (idx, cfg2.guard.arp_watch) {
                    (Some(i), true) => {
                        let entries: Vec<(Ipv4Addr, String)> = nlm_netcfg::neighbors_on(i)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|n| (n.ip, n.mac))
                            .collect();
                        let mut known = cfg2.network.dhcp.allowed_macs.clone();
                        known.extend(leases);
                        inspect(
                            &entries,
                            &fixed,
                            &known,
                            cfg2.network.host_address,
                            cfg2.guard.unknown_device_alert,
                        )
                    }
                    _ => Vec::new(),
                };
                (pins, findings)
            })
            .await;
            if let Ok((pins, findings)) = work {
                {
                    let mut s = h.status.lock().unwrap_or_else(|p| p.into_inner());
                    match pins {
                        Ok(p) => {
                            s.pinned = p.into_iter().map(|(_, ip, mac)| (ip, mac)).collect();
                            s.pin_error = None;
                        }
                        Err(e) => s.pin_error = Some(e),
                    }
                }
                for f in findings {
                    report(&app, &h, &mut throttle, f).await;
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(EVERY) => {}
                _ = stop.changed() => break,
            }
        }
    });
    handle
}
