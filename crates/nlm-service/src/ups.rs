//! UPS monitoring (M6, ported from WinNUT-Client-RS): polls a NUT server, keeps the history
//! (sampling rules of `nlm_nut::history`, 365 days), turns status changes into notifications,
//! and runs the countdown and shutdown / hibernate / sleep of this PC (the service runs as
//! LocalSystem) on a low battery, or when the connection is lost during a power failure. The
//! user can cancel a countdown from the control center or the CLI.
//!
//! Three threads, so that none waits for what another one waits for:
//! - [`countdown_thread`] moves the countdown on and runs the action. Every decision is made in
//!   [`ShutdownTracker`] under one lock.
//! - [`Poller`] waits for the network only. It hands its readings to the countdown, the live
//!   status and the recorder.
//! - [`Recorder`] does everything that needs the database: event list, notifications, history,
//!   calibration, self-tests.

use crate::app::App;
use crate::now;
use log::{info, warn};
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_core::ups::{
    Adjusted, Countdown, CountdownReason, PowerCapabilities, RuntimeCalibration, SelfTestGate, SelfTestSchedule,
    SelfTestStep, ShutdownNumber, StopAction, UpsConfig, UpsLink, UpsSample, UpsStatus, UpsValues,
};
use nlm_ipc::Event;
use nlm_nut::client::NutClient;
use nlm_nut::events::{transition, UpsEvent};
use nlm_nut::history::{HistorySampler, RETENTION_DAYS};

/// History older than this is thinned to one sample per [`COMPACT_BUCKET_SECS`] (status
/// changes stay exact); the charts zoom only within this week.
const COMPACT_AFTER_DAYS: i64 = 7;
const COMPACT_BUCKET_SECS: i64 = 1800;
use nlm_nut::models::{NutConfig, UpsData};
use nlm_nut::shutdown::{
    power_known, Cancel, CancelCause, Change, Clock, Job, Limits, Reason, Refused, Remaining, ShutdownConfig,
    ShutdownTracker, Withdrawn,
};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot, watch, Notify};

pub const SECRET_PASSWORD: &str = "ups.password";
/// The last self-test (kept in the encrypted store's small key-value table).
const STATE_SELF_TEST: &str = "state.ups.selftest";
/// The event list, kept across restarts (JSON of `Vec<UpsLogEntry>`).
const STATE_EVENTS: &str = "state.ups.events";
/// When the last scheduled self-test was started (unix seconds, as text).
const STATE_SELF_TEST_RUN: &str = "state.ups.selftest.run";
/// The UPS that reported a charge ([`target_of`]); only the last one is kept.
const STATE_CHARGE: &str = "state.ups.charge";
/// Which UPS the records belong to, and since when: `{"id": …, "since": unix}`.
const STATE_IDENTITY: &str = "state.ups.identity";
/// [`nlm_core::ups::RuntimeCalibration`] learned from real discharges.
const STATE_CALIBRATION: &str = "state.ups.calibration";
/// History looked at after each discharge (it has to contain the whole discharge).
const CALIBRATION_LOOKBACK: i64 = 7 * 86_400;

#[derive(Default, Clone)]
struct Identity {
    id: String,
    since: i64,
}

fn load_identity(app: &App) -> Option<Identity> {
    let v: serde_json::Value = serde_json::from_slice(&app.secret(STATE_IDENTITY)?).ok()?;
    Some(Identity {
        // As the parser has the names now: an older version stored them as received, and the
        // same UPS must not look like another one.
        id: nlm_nut::parser::clean(v.get("id")?.as_str()?),
        since: v.get("since").and_then(serde_json::Value::as_i64).unwrap_or(0),
    })
}

fn save_identity(app: &App, id: &Identity) {
    let j = serde_json::json!({ "id": id.id, "since": id.since });
    let _ = app.set_secret(STATE_IDENTITY, Some(j.to_string().as_bytes()));
}
/// How long after a test command status changes count as part of the test.
const TEST_WINDOW: i64 = 180;
/// Polls that may fail before the connection counts as lost (and is reported).
const LOST_AFTER: u32 = 3;
const POLL_TIMEOUT: Duration = Duration::from_secs(5);

pub fn values(d: &UpsData) -> UpsValues {
    let mut d = d.clone();
    d.calculate_power();
    UpsValues {
        status: d.status.clone(),
        battery_charge: d.battery_charge,
        battery_runtime: d.battery_runtime,
        battery_voltage: d.battery_voltage,
        input_voltage: d.input_voltage,
        input_frequency: d.input_frequency,
        output_voltage: d.output_voltage,
        load: d.ups_load,
        power_watts: d.power_watts,
        nominal_watts: d.ups_realpower_nominal,
        temperature: d.ambient_temp,
        manufacturer: d.ups_mfr.clone(),
        model: d.ups_model.clone(),
        serial: d.ups_serial.clone(),
        firmware: d.ups_firmware.clone(),
        driver: d.driver_name.clone(),
        battery_type: d.battery_type.clone(),
        beeper: d.ups_beeper_status.clone(),
        output_frequency: d.output_frequency,
        output_current: d.output_current,
        vars: d.all_vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        runtime_calibrated: None,
    }
}

fn save_calibration(app: &App, c: &RuntimeCalibration) {
    if let Ok(j) = serde_json::to_vec(c) {
        let _ = app.set_secret(STATE_CALIBRATION, Some(&j));
    }
}

/// `data` for the shutdown check, and the learned runtime: `battery.runtime` becomes the
/// shorter of the UPS's estimate and the one learned from real discharges.
pub fn calibrated(data: &UpsData, c: Option<&RuntimeCalibration>) -> (UpsData, Option<f64>) {
    let est = c.and_then(|c| c.estimate(data.battery_charge?, data.ups_load.unwrap_or(0.0)));
    let mut d = data.clone();
    if let Some(e) = est {
        d.battery_runtime = Some(d.battery_runtime.map_or(e, |r| r.min(e)));
    }
    (d, est)
}

fn policy(c: &UpsConfig) -> ShutdownConfig {
    ShutdownConfig {
        enabled: c.shutdown.enabled,
        battery_threshold: c.shutdown.battery_percent,
        runtime_threshold: c.shutdown.runtime_secs,
        stop_type: match c.shutdown.action {
            StopAction::Shutdown => nlm_nut::shutdown::StopAction::Shutdown,
            StopAction::Hibernate => nlm_nut::shutdown::StopAction::Hibernate,
            StopAction::Sleep => nlm_nut::shutdown::StopAction::Sleep,
        },
        delay_seconds: c.shutdown.delay_secs as u64,
        trust_fsd: c.shutdown.trust_fsd,
        on_link_loss: c.shutdown.on_link_loss,
    }
}

/// The notification about numbers [`nlm_core::ups::ShutdownPolicy::adjust`] changed.
pub(crate) fn adjusted_text(adjusted: &[Adjusted]) -> String {
    let mut text = String::from("下列設定值超出允許範圍，已改為最接近的允許值：");
    for a in adjusted {
        let (name, unit) = match a.number {
            ShutdownNumber::BatteryPercent => ("電量低於", " %"),
            ShutdownNumber::RuntimeSecs => ("剩餘時間低於", " 秒"),
            ShutdownNumber::DelaySecs => ("倒數", " 秒"),
        };
        let (min, max) = a.number.range().into_inner();
        // A space between "%" and the text, none after "秒".
        let gap = if unit == " %" { " " } else { "" };
        text += &format!(
            "\n{name}：{}{unit}{gap}改為 {}{unit}（允許範圍 {min}～{max}{unit}）",
            a.from, a.to
        );
    }
    text
}

/// "ups@host:port": what the readings belong to.
fn target_of(c: &UpsConfig) -> String {
    format!("{}@{}:{}", c.ups_name, c.host, c.port)
}

fn action_of(a: nlm_nut::shutdown::StopAction) -> StopAction {
    match a {
        nlm_nut::shutdown::StopAction::Shutdown => StopAction::Shutdown,
        nlm_nut::shutdown::StopAction::Hibernate => StopAction::Hibernate,
        nlm_nut::shutdown::StopAction::Sleep => StopAction::Sleep,
    }
}

fn action_text(a: StopAction) -> &'static str {
    match a {
        StopAction::Shutdown => "關機",
        StopAction::Hibernate => "休眠",
        StopAction::Sleep => "睡眠",
    }
}

/// What stops this PC. Replaced in tests: a test build has no other implementation, so no test
/// can shut the computer down.
trait Power: Send + Sync {
    fn capabilities(&self) -> PowerCapabilities;
    fn stop(&self, action: StopAction, message: &str) -> Result<(), String>;
    fn abort(&self);
}

#[cfg(not(test))]
struct SystemPower;

#[cfg(not(test))]
impl Power for SystemPower {
    fn capabilities(&self) -> PowerCapabilities {
        nlm_netcfg::power::capabilities()
    }
    fn stop(&self, action: StopAction, message: &str) -> Result<(), String> {
        nlm_netcfg::power::stop(action, message)
    }
    fn abort(&self) {
        nlm_netcfg::power::abort();
    }
}

/// Fixed times and sizes (smaller in tests).
#[derive(Clone, Copy)]
struct Timing {
    /// The countdown thread's step.
    tick: Duration,
    /// Pause before the next poll after a failed one, and the longest one on battery and
    /// during a countdown.
    retry: Duration,
    limits: Limits,
    /// Records the recorder may be behind, see [`Queue`].
    queue: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_millis(200),
            retry: Duration::from_secs(5),
            limits: Limits::default(),
            queue: 128,
        }
    }
}

/// The total time the PC slept or hibernated since it was started: the time since the start,
/// which includes sleep (GetTickCount64), less the time in the working state
/// (QueryUnbiasedInterruptTime). Both come from the system timer, so the difference is exact
/// to a few ticks (10–16 ms). Microsoft does not say on which side Modern Standby counts; see
/// `Limits::stall` for that. None: could not be read in one go.
#[cfg(windows)]
fn asleep() -> Option<Duration> {
    // Declared here: windows-sys has them behind features this workspace does not enable.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTickCount64() -> u64;
        fn QueryUnbiasedInterruptTime(time: *mut u64) -> i32;
    }
    let working = || {
        let mut t = 0u64;
        // SAFETY: writes one u64 to a valid pointer.
        (unsafe { QueryUnbiasedInterruptTime(&mut t) } != 0).then(|| Duration::from_nanos(t.saturating_mul(100)))
    };
    for _ in 0..20 {
        let before = working()?;
        // SAFETY: no arguments, no preconditions.
        let since_start = Duration::from_millis(unsafe { GetTickCount64() });
        // Interrupted in between, the pause would look like (missing) sleep: read again.
        if working()? - before <= Duration::from_millis(50) {
            return Some(since_start.saturating_sub(before));
        }
    }
    None
}

/// Elsewhere the monotonic clock itself stops during a sleep (Linux).
#[cfg(not(windows))]
fn asleep() -> Option<Duration> {
    None
}

/// How long the action waits for its notification to be stored; the shutdown must not depend
/// on the database.
const RECORD_WAIT: Duration = Duration::from_secs(2);
/// How often the idle recorder looks whether the service stops.
const RECORD_TICK: Duration = Duration::from_millis(200);
/// How long "shut down now" waits for the result (hibernate and sleep return after waking up).
const NOW_WAIT: Duration = Duration::from_secs(5);

/// The settings the poller works with. They come from the configuration and the database when
/// one of the two changes ([`App::publish_ups`]): the poller itself never waits for either.
#[derive(Clone, PartialEq)]
struct Settings {
    cfg: UpsConfig,
    password: String,
}

/// The stored NUT password (empty: none).
pub(crate) fn password(app: &App) -> Result<String, String> {
    app.stored_ups_password(&app.store())
}

pub(crate) fn stored_password(store: &nlm_store::Store) -> Result<String, String> {
    match crate::app::read_secret(store, SECRET_PASSWORD) {
        Ok(v) => Ok(v.map(|v| String::from_utf8_lossy(&v).into_owned()).unwrap_or_default()),
        Err(e) => Err(format!("the stored NUT password could not be read: {e}")),
    }
}

/// The server the password belongs to.
pub(crate) fn server_of(c: &UpsConfig) -> String {
    format!("{}:{}", c.host.trim().to_ascii_lowercase(), c.port)
}

/// An entry for the event list and a notification.
struct Effect {
    at: i64,
    level: &'static str,
    event: String,
    severity: Severity,
    title: String,
    body: String,
    key: &'static str,
    /// Told when it is stored.
    done: Option<std::sync::mpsc::Sender<()>>,
}

/// One successful poll, for the recorder.
struct Reading {
    settings: Arc<Settings>,
    at: i64,
    data: UpsData,
    /// The learned runtime.
    estimate: Option<f64>,
    test: Testing,
}

/// Work for the recorder ([`record_thread`]), in the order in which it happened.
enum Record {
    Effect(Effect),
    Connected {
        at: i64,
        target: String,
    },
    Reading(Box<Reading>),
    /// [`LOST_AFTER`] polls failed.
    Lost {
        at: i64,
        target: String,
        error: String,
    },
    /// Connecting anew with other settings.
    Reconfigured,
    /// Monitoring was switched off.
    Off,
    ResetCalibration {
        at: i64,
    },
}

/// A full queue may grow to this many times its size, for what must not be left out.
const QUEUE_HARD: usize = 8;

/// From the poller and the countdown to the recorder. Adding never waits: when the recorder
/// is `size` records behind (the database hangs), plain history samples are left out, new
/// ones and then the oldest. Everything else is kept, up to [`QUEUE_HARD`] times the size;
/// beyond that the oldest record goes, and the event list says so afterwards.
struct Queue {
    size: usize,
    inner: Mutex<Queued>,
    wake: Condvar,
}

#[derive(Default)]
struct Queued {
    /// (plain sample, record)
    list: std::collections::VecDeque<(bool, Record)>,
    skipped: usize,
    lost: usize,
    /// The recorder is storing one.
    working: bool,
}

impl Queue {
    fn new(size: usize) -> Self {
        Self {
            size,
            inner: Default::default(),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queued> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `sample`: the record may be left out.
    fn push(&self, sample: bool, r: Record) {
        let mut q = self.lock();
        if q.list.len() >= self.size {
            if sample {
                q.skipped += 1;
                return;
            }
            if let Some(i) = q.list.iter().position(|(sample, _)| *sample) {
                q.list.remove(i);
                q.skipped += 1;
            } else if q.list.len() >= self.size * QUEUE_HARD {
                q.list.pop_front();
                q.lost += 1;
            }
        }
        q.list.push_back((sample, r));
        self.wake.notify_one();
    }

    fn next(&self, wait: Duration) -> Option<Record> {
        let q = self.lock();
        let (mut q, _) = self
            .wake
            .wait_timeout_while(q, wait, |q| q.list.is_empty())
            .unwrap_or_else(|p| p.into_inner());
        let r = q.list.pop_front().map(|(_, r)| r);
        q.working = r.is_some();
        r
    }

    /// The record from [`Queue::next`] is dealt with.
    fn done(&self) {
        self.lock().working = false;
    }

    /// Records not stored yet.
    fn pending(&self) -> usize {
        let q = self.lock();
        q.list.len() + usize::from(q.working)
    }

    /// (samples left out, records lost) since the last call.
    fn gaps(&self) -> (usize, usize) {
        let mut q = self.lock();
        (std::mem::take(&mut q.skipped), std::mem::take(&mut q.lost))
    }
}

struct Engine {
    tracker: ShutdownTracker,
    /// A "shut down now" waiting for the result.
    waiter: Option<oneshot::Sender<Result<(), String>>>,
    /// The last reading of the watched UPS that tells about the power ([`power_known`]), for the
    /// notifications about a lost connection. Set and dropped under the same lock as the
    /// tracker's own last reading, but kept when that one is dropped after a sleep or the
    /// action. So it is only for [`Reason::LinkLost`]: the tracker decides that by a reading
    /// it still has, which is then this one. Take it together with the decision; afterwards the
    /// settings may change.
    last_state: Option<Arc<UpsValues>>,
}

impl Engine {
    fn new(tracker: ShutdownTracker) -> Self {
        Self {
            tracker,
            waiter: None,
            last_state: None,
        }
    }
}

/// Shared by the poller, the countdown thread, the recorder and the requests. None of these
/// locks may be held while waiting for the database, except `saving`.
/// Lock order: `status`, then `engine`; never the other way round. The others are taken alone.
struct Core {
    engine: Mutex<Engine>,
    /// Wakes the countdown thread.
    wake: Condvar,
    origin: Instant,
    status: Mutex<UpsStatus>,
    /// None until the recorder has read them.
    settings: Mutex<Option<Arc<Settings>>>,
    /// The password in `settings` is not what the database has: it could not be read.
    password_unread: AtomicBool,
    calibration: Mutex<Option<RuntimeCalibration>>,
    /// The recorder runs; `recorded` tells when it ends.
    recording: Mutex<bool>,
    recorded: Condvar,
    /// Held while the event list is saved, so an older list never replaces a newer one.
    saving: Mutex<()>,
    events: broadcast::Sender<Event>,
    queue: Queue,
    power: Box<dyn Power>,
    tick: Duration,
    #[cfg(test)]
    faults: tests::Faults,
}

fn shown(r: Remaining) -> Countdown {
    let ms = u64::try_from(r.time.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX);
    Countdown {
        action: action_of(r.action),
        remaining_secs: ms.div_ceil(1000),
        reason: match r.reason {
            Reason::LowBattery => CountdownReason::LowBattery,
            Reason::LinkLost => CountdownReason::LinkLost,
        },
        remaining_ms: ms,
    }
}

impl Core {
    /// Monotonic time for the tracker. On Windows it goes on while the PC sleeps.
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    /// Read with the engine locked. The time first: a sleep before it is then in `asleep`.
    fn clock(&self) -> Clock {
        let time = self.now();
        Clock { time, asleep: asleep() }
    }

    fn engine(&self) -> MutexGuard<'_, Engine> {
        self.engine.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn status(&self) -> MutexGuard<'_, UpsStatus> {
        self.status.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The countdown and whether the user cancelled, as of now.
    fn countdown(&self) -> (Option<Countdown>, bool) {
        let e = self.engine();
        (e.tracker.remaining(self.now()).map(shown), e.tracker.user_aborted())
    }

    /// Publishes the countdown when it changed: start, end, reason, action, or each second.
    fn sync(&self) {
        let mut st = self.status();
        let (c, cancelled) = self.countdown();
        let key = |c: &Option<Countdown>| c.map(|c| (c.action, c.reason, c.remaining_secs));
        if key(&st.countdown) != key(&c) || st.cancelled != cancelled {
            (st.countdown, st.cancelled) = (c, cancelled);
            // Sent under the lock, so the events keep their order.
            let _ = self.events.send(Event::Ups(Box::new(st.clone())));
        }
    }

    /// One step of the tracker, with what follows from it.
    fn step<R>(&self, values: Option<&UpsValues>, f: impl FnOnce(&mut Engine, Clock) -> (R, Vec<Change>)) -> R {
        let (r, changes, last_state) = {
            let mut e = self.engine();
            let now = self.clock();
            let (r, changes) = f(&mut e, now);
            (r, changes, e.last_state.clone())
        };
        self.report(changes, values, last_state.as_deref());
        self.sync();
        r
    }

    fn effect(&self, e: Effect) {
        self.queue.push(false, Record::Effect(e));
    }

    fn settings(&self) -> Option<Arc<Settings>> {
        self.settings.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn calibration(&self) -> Option<RuntimeCalibration> {
        *self.calibration.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Notifications and events for what the tracker did. `last_state`: from the engine, at
    /// the time of the changes.
    fn report(&self, changes: Vec<Change>, values: Option<&UpsValues>, last_state: Option<&UpsValues>) {
        for c in changes {
            let v = values.cloned().or_else(|| self.status().values.clone());
            let last = v.as_ref().map(describe).unwrap_or_default();
            let e = match c {
                Change::Started { action, reason, secs } => {
                    let act = action_text(action_of(action));
                    let (what, key, last) = match reason {
                        Reason::LowBattery => ("電量不足", "countdown", last),
                        Reason::LinkLost => (
                            "停電期間失去 UPS 連線",
                            "countdown-link",
                            format!("最後一次讀數：{}", last_state.map(describe).unwrap_or_default()),
                        ),
                    };
                    warn!("ups: {what}: {act} in {secs} s ({last})");
                    Effect {
                        at: now(),
                        level: "error",
                        event: format!("{what}：{secs} 秒後{act}"),
                        severity: Severity::Critical,
                        title: format!("{}：{secs} 秒後{act}", reason_title(reason)),
                        body: format!("{last}\n\n可在控制中心的「UPS」頁取消，或執行 nlm-cli ups cancel。"),
                        key,
                        done: None,
                    }
                }
                Change::Cancelled { cause, .. } => {
                    // A key each: a repeat within minutes is merged into the notification it
                    // repeats, and these are different messages.
                    let (text, key) = match cause {
                        CancelCause::Recovered if v.as_ref().is_some_and(|v| v.on_battery()) => {
                            ("電量與剩餘時間在門檻以上，已取消自動關機", "restored-charge")
                        }
                        CancelCause::Recovered => ("電力恢復，已取消自動關機", "restored"),
                        CancelCause::Settings => ("UPS 設定已變更，已取消自動關機", "restored-settings"),
                        CancelCause::Slept => ("電腦已從睡眠恢復，已取消先前的自動關機倒數", "restored-slept"),
                    };
                    info!("ups: countdown ended ({cause:?})");
                    Effect {
                        at: now(),
                        level: "info",
                        event: text.into(),
                        severity: Severity::Notice,
                        title: text.into(),
                        body: last,
                        key,
                        done: None,
                    }
                }
            };
            self.effect(e);
        }
    }

    /// Runs the action the tracker decided on (countdown thread only).
    fn run(&self, job: Job, last_state: Option<&UpsValues>) {
        let action = action_of(job.action);
        let act = action_text(action);
        warn!("ups: running {action:?} ({:?})", job.reason);
        let (done, stored) = std::sync::mpsc::channel();
        self.effect(Effect {
            at: now(),
            level: "error",
            event: format!("正在{act}"),
            severity: Severity::Critical,
            title: format!("{}：正在{act}", reason_title(job.reason)),
            body: match job.reason {
                Reason::LowBattery => self.status().values.as_ref().map(describe).unwrap_or_default(),
                Reason::LinkLost => last_state.map(describe).unwrap_or_default(),
            },
            key: "execute",
            done: Some(done),
        });
        let _ = stored.recv_timeout(RECORD_WAIT);
        let result = self.power.stop(
            action,
            match job.reason {
                Reason::LowBattery => "NasLanManager: UPS battery low",
                Reason::LinkLost => "NasLanManager: UPS connection lost during a power failure",
            },
        );
        self.ran(action, result);
    }

    /// The action was started, or why not.
    fn ran(&self, action: StopAction, result: Result<(), String>) {
        #[cfg(test)]
        self.faults.recovery.trip();
        let act = action_text(action);
        let (goes_on, waiter) = {
            let mut e = self.engine();
            let now = self.clock();
            (e.tracker.finished(now, result.is_ok()), e.waiter.take())
        };
        if let Err(e) = &result {
            log::error!("ups: {action:?} failed: {e}");
            let next = if goes_on {
                "倒數繼續。"
            } else {
                "一分鐘後若仍符合條件，會重新倒數。"
            };
            self.effect(Effect {
                at: now(),
                level: "error",
                event: format!("無法{act}：{e}"),
                severity: Severity::Critical,
                title: format!("UPS 自動關機失敗：無法{act}"),
                body: format!("{e}\n\n{next}請自行儲存工作並關機。"),
                key: "execute-failed",
                done: None,
            });
        }
        self.sync();
        if let Some(w) = waiter {
            let _ = w.send(result);
        }
    }
}

fn reason_title(r: Reason) -> &'static str {
    match r {
        Reason::LowBattery => "UPS 電量不足",
        Reason::LinkLost => "停電期間失去 UPS 連線",
    }
}

/// The service stops (or is gone).
fn stopping(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

/// Runs `f`; a panic (its text is in the log, see `main`) ends only `f`. Every lock is taken
/// again afterwards, and a poisoned one is accepted.
fn guarded<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
    if r.is_none() {
        log::error!("ups: {what} panicked; it goes on");
    }
    r
}

/// Reports a thread that ends although the service goes on.
struct Watchdog<'a> {
    core: &'a Core,
    stop: &'a watch::Receiver<bool>,
    what: &'static str,
}

impl Drop for Watchdog<'_> {
    fn drop(&mut self) {
        if !stopping(self.stop) {
            no_shutdown(self.core, self.what, "the thread ended");
        }
    }
}

/// Moves the countdown on, whatever the network and the database do, and runs the action.
fn countdown_thread(core: &Core, stop: &watch::Receiver<bool>) {
    let _watchdog = Watchdog {
        core,
        stop,
        what: "倒數",
    };
    loop {
        match guarded("the countdown thread", || countdown_step(core, stop)) {
            Some(true) => {}
            Some(false) => return,
            // Not in a tight loop, should it happen every time.
            None => std::thread::sleep(Duration::from_secs(1)),
        }
    }
}

/// False: the service stops.
fn countdown_step(core: &Core, stop: &watch::Receiver<bool>) -> bool {
    // Still without a result: a panic came in between. It must not leave a countdown standing
    // at zero, so it counts as a failed action.
    let left_over = core.engine().tracker.taken();
    if let Some(job) = left_over {
        core.ran(action_of(job.action), Err("internal error, see service.log".into()));
    }
    let (changes, job, last_state) = {
        let e = core.engine();
        let (mut e, _) = core.wake.wait_timeout(e, core.tick).unwrap_or_else(|p| p.into_inner());
        if stopping(stop) {
            // Nothing is accepted from here on.
            *e = Engine::new(ShutdownTracker::default());
            return false;
        }
        let now = core.clock();
        (e.tracker.tick(now), e.tracker.take_job(), e.last_state.clone())
    };
    core.report(changes, None, last_state.as_deref());
    core.sync();
    if let Some(job) = job {
        core.run(job, last_state.as_deref());
    }
    true
}

/// `what` does not work: the user has to know that nothing will shut the PC down.
fn no_shutdown(core: &Core, what: &str, e: &str) {
    log::error!("ups: {what}: automatic shutdown will not work: {e}");
    core.effect(Effect {
        at: now(),
        level: "error",
        event: format!("自動關機無法運作：{what}（{e}）"),
        severity: Severity::Critical,
        title: "UPS 自動關機無法運作".into(),
        body: format!("「{what}」沒有執行（{e}）。停電時電腦不會自動關機；請重新啟動 NasLanManager 服務。"),
        key: "countdown-thread",
        done: None,
    });
}

#[derive(Clone, Copy)]
struct Testing {
    /// Unix time it was started from here (0: it was not).
    started: i64,
    running: bool,
}

#[derive(Clone)]
pub struct UpsHandle {
    core: Arc<Core>,
    nudge: Arc<Notify>,
    /// Unix time a battery test was started from here (0: none).
    test_started: Arc<AtomicI64>,
}

impl UpsHandle {
    fn new(events: broadcast::Sender<Event>, power: Box<dyn Power>, timing: Timing) -> Self {
        let core = Core {
            engine: Mutex::new(Engine::new(ShutdownTracker::new(timing.limits))),
            wake: Condvar::new(),
            origin: Instant::now(),
            status: Default::default(),
            settings: Default::default(),
            password_unread: Default::default(),
            recording: Default::default(),
            recorded: Condvar::new(),
            calibration: Default::default(),
            saving: Mutex::new(()),
            events,
            queue: Queue::new(timing.queue),
            power,
            tick: timing.tick,
            #[cfg(test)]
            faults: Default::default(),
        };
        Self {
            core: Arc::new(core),
            nudge: Default::default(),
            test_started: Default::default(),
        }
    }

    /// A test command was sent: the coming OB / OL changes are the test, not an outage.
    pub fn test_started(&self) {
        self.test_started.store(now(), Ordering::SeqCst);
        self.nudge.notify_one();
    }

    pub fn status(&self) -> UpsStatus {
        let mut st = self.core.status().clone();
        (st.countdown, st.cancelled) = self.core.countdown();
        st
    }

    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    /// The user cancels the countdown (or a delayed shutdown already started). Once this
    /// returned Ok, the countdown's action does not run.
    pub fn cancel_shutdown(&self) -> Result<(), String> {
        let answer = self.core.step(None, |e, now| e.tracker.cancel(now));
        match answer {
            Cancel::Running => return Err("too late: the action is already running".into()),
            // Perhaps Windows can still be stopped; nobody can promise it.
            Cancel::AlreadyRan => {
                info!("ups: cancel after the action ran; trying to stop it");
                self.core.power.abort();
                return Err("too late: the action already ran".into());
            }
            Cancel::Nothing => {}
            Cancel::Done => {
                info!("ups: shutdown countdown cancelled by the user");
                self.core.effect(Effect {
                    at: now(),
                    level: "warning",
                    event: "使用者取消了自動關機".into(),
                    severity: Severity::Warning,
                    title: "已取消 UPS 自動關機".into(),
                    body: "電力恢復前不會再倒數；請自行儲存工作並關機。".into(),
                    key: "cancel",
                    done: None,
                });
            }
        }
        self.core.power.abort();
        Ok(())
    }

    /// Runs the action set in the configuration now, only during a countdown. An error: there
    /// was none, or the action failed (the countdown goes on).
    pub async fn shutdown_now(&self) -> Result<(), String> {
        let (tx, mut rx) = oneshot::channel();
        self.core
            .step(None, |e, now| {
                let (r, changes) = e.tracker.shutdown_now(now);
                if r.is_ok() {
                    e.waiter = Some(tx);
                }
                (r, changes)
            })
            .map_err(|e| match e {
                Refused::NoCountdown => "no shutdown countdown is running",
                Refused::AlreadyRunning => "the action is already running",
            })?;
        info!("ups: the user does not wait for the countdown");
        self.core.wake.notify_one();
        if let Ok(r) = tokio::time::timeout(NOW_WAIT, &mut rx).await {
            return r.unwrap_or_else(|_| Err("the service is stopping".into()));
        }
        let withdrawn = self.core.step(None, |e, _| {
            let w = e.tracker.withdraw();
            if w != Withdrawn::Started {
                e.waiter = None;
            }
            (w, Vec::new())
        });
        match withdrawn {
            Withdrawn::Resumed => return Err("the action could not be started; the countdown goes on".into()),
            Withdrawn::Over => {
                return Err(
                    "the action was not started; the countdown is over (the power is back, or the settings changed)"
                        .into(),
                )
            }
            Withdrawn::Started => {}
        }
        // Under way (the PC is going down, or to sleep), unless the result came just now.
        match rx.try_recv() {
            Ok(r) => r,
            Err(oneshot::error::TryRecvError::Empty) => Ok(()),
            Err(oneshot::error::TryRecvError::Closed) => Err("the service is stopping".into()),
        }
    }

    /// The settings in effect, for the countdown at once (also while a poll waits for the
    /// network), and for the next poll: [`UpsHandle::nudge`] afterwards. The two belong
    /// together, so the password never goes to another server. Called by [`App`] under its
    /// configuration lock, so an older one never replaces a newer one.
    ///
    /// A password that could not be read: the one in use stays while the server is the same,
    /// another server gets none. The recorder tries again.
    pub(crate) fn publish(&self, c: &UpsConfig, password: Result<String, String>) {
        self.configure(c);
        let mut settings = self.core.settings.lock().unwrap_or_else(|p| p.into_inner());
        let unread = password.is_err();
        let password = password.unwrap_or_else(|e| {
            if !self.core.password_unread.load(Ordering::SeqCst) {
                warn!("ups: {e}; trying again");
            }
            settings
                .as_ref()
                .filter(|s| server_of(&s.cfg) == server_of(c))
                .map(|s| s.password.clone())
                .unwrap_or_default()
        });
        self.core.password_unread.store(unread, Ordering::SeqCst);
        *settings = Some(Arc::new(Settings {
            cfg: c.clone(),
            password,
        }));
    }

    /// After the service was told to stop: waits until the recorder has stored what is queued,
    /// at most [`STOP_WAIT`] (the database may hang). Blocks the thread. False: not everything
    /// was stored.
    pub fn wait_recorded(&self) -> bool {
        let running = self.core.recording.lock().unwrap_or_else(|p| p.into_inner());
        let (running, _) = self
            .core
            .recorded
            .wait_timeout_while(running, STOP_WAIT, |r| *r)
            .unwrap_or_else(|p| p.into_inner());
        let left = self.core.queue.pending();
        if left > 0 {
            warn!("ups: the service stops; {left} records were not stored");
        }
        !*running && left == 0
    }

    fn configure(&self, c: &UpsConfig) {
        let source = (c.enabled && c.issue().is_none()).then(|| target_of(c));
        let policy = policy(c);
        #[cfg(test)]
        let policy = self.core.faults.hurry(policy);
        self.core.step(None, |e, now| {
            if e.tracker.source() != source.as_deref() {
                e.last_state = None;
            }
            ((), e.tracker.configure(now, source.as_deref(), policy))
        });
    }

    /// Whether a battery self-test runs at `t`: started here a moment ago, or reported.
    fn testing(&self, v: &UpsValues, t: i64) -> Testing {
        let started = self.test_started.load(Ordering::SeqCst);
        let reported = v
            .var("ups.test.result")
            .is_some_and(|r| r.to_ascii_lowercase().contains("in progress"));
        Testing {
            started,
            running: reported || (started > 0 && t - started < TEST_WINDOW),
        }
    }

    fn reading(&self, target: &str, data: &UpsData, testing: bool, v: &UpsValues) {
        self.core.step(Some(v), |e, now| {
            // Not a late answer from the UPS before.
            if e.tracker.source() == Some(target) && power_known(&v.status) {
                e.last_state = Some(Arc::new(v.clone()));
            }
            ((), e.tracker.reading(now, target, data, testing))
        });
    }

    fn poll_failed(&self, target: &str) {
        self.core.step(None, |e, now| ((), e.tracker.poll_failed(now, target)));
    }

    /// Forget the learned runtime.
    pub fn reset_calibration(&self) {
        self.core.queue.push(false, Record::ResetCalibration { at: now() });
    }

    fn set_calibration(&self, c: RuntimeCalibration) {
        *self.core.calibration.lock().unwrap_or_else(|p| p.into_inner()) = Some(c);
        self.update(|s| s.calibration = Some(c));
    }

    /// A shutdown countdown or the action runs, or the UPS was on battery when it was last
    /// heard of: no scheduled self-test then.
    fn busy(&self) -> bool {
        self.core.engine().tracker.busy()
    }

    /// Whether a scheduled self-test may start now: on mains, connected, nothing going on.
    fn may_test(&self) -> bool {
        let on_mains = {
            let st = self.core.status();
            st.link == UpsLink::Connected && st.values.as_ref().is_some_and(|v| !v.on_battery())
        };
        let started = self.test_started.load(Ordering::SeqCst);
        on_mains && !self.busy() && (started == 0 || now() - started >= TEST_WINDOW)
    }

    fn update(&self, f: impl FnOnce(&mut UpsStatus)) {
        let mut st = self.core.status();
        let before = st.clone();
        f(&mut st);
        // Not `f`'s business, and compared without the running milliseconds.
        (st.countdown, st.cancelled) = (before.countdown, before.cancelled);
        if *st != before {
            (st.countdown, st.cancelled) = self.core.countdown();
            // Sent under the lock, so the events keep their order.
            let _ = self.core.events.send(Event::Ups(Box::new(st.clone())));
        }
    }
}

/// Adds an entry to the event list on the UPS page. Waits for the database: only for the
/// recorder and the requests.
fn log_event(app: &App, h: &UpsHandle, at: i64, level: &str, text: impl Into<String>) {
    let text = text.into();
    h.update(|s| s.log(at, level, text));
    let _saving = h.core.saving.lock().unwrap_or_else(|p| p.into_inner());
    // Copied first: the status must not stay locked while the database works.
    let events = h.core.status().events.clone();
    if let Ok(j) = serde_json::to_vec(&events) {
        let _ = app.set_secret(STATE_EVENTS, Some(&j));
    }
}

/// The newest self-test result in the records: event entries "UPS 自我測試…（<result>）" or
/// notifications "UPS 自我測試…" with "結果：<result>".
/// Records older than the current UPS (see [`STATE_IDENTITY`]) are not used.
fn recover_self_test(app: &App, events: &[nlm_core::ups::UpsLogEntry]) -> Option<nlm_core::ups::UpsSelfTest> {
    let floor = load_identity(app).map_or(0, |i| i.since);
    let from_text = |text: &str| -> Option<String> {
        let rest = text.strip_prefix("UPS 自我測試")?;
        let open = rest.rfind('（')?;
        let inner = rest[open + '（'.len_utf8()..].strip_suffix('）')?;
        nlm_core::ups::final_test_result(inner).then(|| inner.to_string())
    };
    let from_events = events
        .iter()
        .rev()
        .filter(|e| e.ts >= floor)
        .find_map(|e| from_text(&e.text).map(|r| (e.ts, r)));
    let q = nlm_core::notification::Query {
        folder: None,
        sources: vec![Source::Nut],
        text: Some("UPS 自我測試".into()),
        since: Some(floor),
        limit: 1,
        ..Default::default()
    };
    let from_inbox = app.store().list_notifications(&q).ok().and_then(|v| {
        v.into_iter().find_map(|n| {
            let r = n.body.lines().next()?.strip_prefix("結果：")?.trim().to_string();
            nlm_core::ups::final_test_result(&r).then_some((n.received_at, r))
        })
    });
    let (at, result) = match (from_events, from_inbox) {
        (Some(a), Some(b)) => {
            if a.0 >= b.0 {
                a
            } else {
                b
            }
        }
        (a, b) => a.or(b)?,
    };
    Some(nlm_core::ups::UpsSelfTest {
        last_result: result,
        last_at: Some(at),
        running_since: None,
    })
}

async fn notify(app: &App, at: i64, target: &str, severity: Severity, title: String, body: String, key: &str) {
    let n = NewNotification {
        source: Source::Nut,
        origin: target.to_string(),
        severity,
        title,
        body,
        tags: vec!["ups".into()],
        raw: None,
        dedupe_key: Some(format!("ups:{target}:{key}")),
        received_at: at,
    };
    if let Err(e) = app.ingest(n.clamp()).await {
        warn!("ups: storing a notification failed: {e}");
    }
}

fn describe(v: &UpsValues) -> String {
    let mut parts = vec![format!("狀態 {}", v.status)];
    if let Some(c) = v.battery_charge {
        parts.push(format!("電量 {c:.0}%"));
    }
    if let Some(r) = v.battery_runtime {
        parts.push(format!("剩餘約 {:.0} 分鐘", r / 60.0));
    }
    if let Some(l) = v.load {
        parts.push(format!("負載 {l:.0}%"));
    }
    if let Some(i) = v.input_voltage {
        parts.push(format!("輸入 {i:.0} V"));
    }
    parts.join("，")
}

pub fn start(app: Arc<App>, stop: watch::Receiver<bool>) -> UpsHandle {
    #[cfg(not(test))]
    let power = SystemPower;
    #[cfg(test)]
    let power = tests::FakePower::default();
    start_with(app, stop, Box::new(power), Timing::default())
}

fn start_with(app: Arc<App>, stop: watch::Receiver<bool>, power: Box<dyn Power>, timing: Timing) -> UpsHandle {
    let h = UpsHandle::new(app.event_sender(), power, timing);
    {
        let recording = Recording::new(&h.core);
        let (h, stop) = (h.clone(), stop.clone());
        let spawned = std::thread::Builder::new()
            .name("ups-records".into())
            .spawn(move || record_thread(app, h, &stop, timing.retry, recording));
        if let Err(e) = spawned {
            // It also hands over the settings, so nothing works, and nothing can be stored.
            log::error!("ups: no recorder thread, UPS monitoring will not work: {e}");
        }
    }
    {
        let (core, stop) = (h.core.clone(), stop.clone());
        let spawned = std::thread::Builder::new()
            .name("ups-countdown".into())
            .spawn(move || countdown_thread(&core, &stop));
        if let Err(e) = spawned {
            no_shutdown(&h.core, "倒數", &e.to_string());
        }
    }
    {
        let (h, stop) = (h.clone(), stop.clone());
        let core = h.core.clone();
        let spawned = std::thread::Builder::new()
            .name("ups-poll".into())
            .spawn(move || poll_thread(h, stop, timing));
        if let Err(e) = spawned {
            no_shutdown(&core, "讀取 UPS 狀態", &e.to_string());
        }
    }
    h
}

/// The recorder runs, until this is dropped (however it ends, or if it never started).
struct Recording(Arc<Core>);

impl Recording {
    fn new(core: &Arc<Core>) -> Self {
        *core.recording.lock().unwrap_or_else(|p| p.into_inner()) = true;
        Self(core.clone())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        *self.0.recording.lock().unwrap_or_else(|p| p.into_inner()) = false;
        self.0.recorded.notify_all();
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Reads the UPS and hands every result to the countdown and to the recorder. It has a thread
/// and a runtime of its own, and waits only for the network: neither the database nor a busy
/// service can keep it from noticing that the power is back, or that the server is gone.
struct Poller {
    h: UpsHandle,
    timing: Timing,
    client: Option<(Arc<Settings>, NutClient)>,
    failures: u32,
    /// Monitoring is off, and the recorder knows.
    off: bool,
    /// What the last recorded reading said (status, test result, identity); None: something
    /// else happened since. The same again is a plain sample for the history.
    last: Option<(String, String, Option<String>)>,
}

fn poll_thread(h: UpsHandle, mut stop: watch::Receiver<bool>, timing: Timing) {
    let core = h.core.clone();
    let watched = stop.clone();
    let _watchdog = Watchdog {
        core: &core,
        stop: &watched,
        what: "讀取 UPS 狀態",
    };
    let mut p = Poller {
        h,
        timing,
        client: None,
        failures: 0,
        off: false,
        last: None,
    };
    while !stopping(&stop) {
        let r = guarded("the poller", || -> std::io::Result<()> {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            rt.block_on(async {
                tokio::select! {
                    biased;
                    _ = stopped(&mut stop) => {}
                    _ = p.run() => {}
                }
            });
            Ok(())
        });
        let e = match r {
            Some(Ok(())) => return,
            Some(Err(e)) => e.to_string(),
            None => "internal error, see service.log".into(),
        };
        // It counts as a failed poll: on battery, the countdown must not wait for good.
        guarded("the poller", || {
            p.client = None;
            let settings = p.h.core.settings();
            if let Some(s) = settings.filter(|s| s.cfg.enabled) {
                p.failed(&s, e);
            }
        });
        std::thread::sleep(Duration::from_secs(1));
    }
}

impl Poller {
    async fn run(&mut self) {
        loop {
            let wait = self.round().await;
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.h.nudge.notified() => {}
            }
        }
    }

    /// One poll; the time until the next one.
    async fn round(&mut self) -> Duration {
        #[cfg(test)]
        self.h.core.faults.poll.trip();
        // A nudge follows the settings.
        let Some(s) = self.h.core.settings() else {
            return Duration::from_secs(10);
        };
        let password_set = !s.password.is_empty();
        if !s.cfg.enabled || s.cfg.issue().is_some() {
            if let Some((_, mut c)) = self.client.take() {
                let _ = c.disconnect().await;
            }
            self.last = None;
            if !std::mem::replace(&mut self.off, true) {
                self.h.core.queue.push(false, Record::Off);
            }
            // Readings go; what was recorded (last self-test, event list) stays.
            self.h.update(|st| {
                *st = UpsStatus {
                    power: st.power,
                    password_set,
                    self_test: nlm_core::ups::UpsSelfTest {
                        running_since: None,
                        ..st.self_test.clone()
                    },
                    events: std::mem::take(&mut st.events),
                    ..Default::default()
                }
            });
            return Duration::from_secs(10);
        }
        self.off = false;
        let target = target_of(&s.cfg);
        if self.client.as_ref().is_some_and(|(k, _)| **k != *s) {
            if let Some((_, mut c)) = self.client.take() {
                let _ = c.disconnect().await;
            }
            self.last = None;
            self.h.core.queue.push(false, Record::Reconfigured);
        }
        if self.client.is_none() {
            self.h.update(|st| {
                st.link = UpsLink::Connecting;
                st.target = target.clone();
                st.password_set = password_set;
            });
            let mut c = NutClient::new(NutConfig {
                host: s.cfg.host.clone(),
                port: s.cfg.port,
                username: (!s.cfg.username.is_empty()).then(|| s.cfg.username.clone()),
                password: password_set.then(|| s.password.clone()),
            });
            match c.connect().await {
                Ok(()) => {
                    self.client = Some((s.clone(), c));
                    self.last = None;
                    let (at, target) = (now(), target.clone());
                    self.h.core.queue.push(false, Record::Connected { at, target });
                }
                Err(e) => info!("ups: connecting to {target}: {e}"),
            }
        }
        let poll = match self.client.as_mut() {
            Some((_, c)) => match tokio::time::timeout(POLL_TIMEOUT, c.get_ups_data(&s.cfg.ups_name)).await {
                Ok(Ok(d)) => Ok(d),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("timed out".to_string()),
            },
            None => Err(format!("cannot connect to {}:{}", s.cfg.host, s.cfg.port)),
        };
        match poll {
            Ok(data) => self.read(s.clone(), &target, data),
            Err(e) => {
                self.failed(&s, e);
                if let Some((_, mut c)) = self.client.take() {
                    let _ = c.disconnect().await;
                }
            }
        }
        // Retry slower while the server cannot be reached, but never later than that on battery
        // and during a countdown.
        let poll = Duration::from_secs(s.cfg.poll_secs as u64);
        let retry = self.timing.retry;
        match (self.failures > 0, self.h.core.engine().tracker.urgent()) {
            (true, true) => retry,
            (true, false) => poll.max(retry),
            (false, true) => poll.min(retry),
            (false, false) => poll,
        }
    }

    fn read(&mut self, settings: Arc<Settings>, target: &str, data: UpsData) {
        let at = now();
        // The shutdown check uses the shorter of the UPS's and the learned runtime.
        let (effective, estimate) = calibrated(&data, self.h.core.calibration().as_ref());
        let mut v = values(&data);
        v.runtime_calibrated = estimate;
        let test = self.h.testing(&v, at);
        self.failures = 0;
        let says = (
            v.status.trim().to_string(),
            v.var("ups.test.result").unwrap_or("").to_string(),
            v.identity(),
        );
        let sample = self.last.as_ref() == Some(&says);
        self.last = Some(says);
        self.h.update(|st| {
            st.link = UpsLink::Connected;
            st.target = target.to_string();
            st.values = Some(v.clone());
            st.updated_at = Some(at);
            st.password_set = !settings.password.is_empty();
            st.self_test.running_since = if test.running {
                let since = if test.started > 0 { test.started } else { at };
                st.self_test.running_since.or(Some(since))
            } else {
                None
            };
        });
        // Before the countdown hears of it, so that "power lost" is recorded before "shutting
        // down in 60 s". Neither waits for anything.
        let reading = Reading {
            settings,
            at,
            data,
            estimate,
            test,
        };
        self.h.core.queue.push(sample, Record::Reading(Box::new(reading)));
        self.h.reading(target, &effective, test.running, &v);
    }

    fn failed(&mut self, s: &Settings, error: String) {
        let target = target_of(&s.cfg);
        self.h.poll_failed(&target);
        self.failures = self.failures.saturating_add(1);
        self.last = None;
        if self.failures == LOST_AFTER {
            let lost = Record::Lost {
                at: now(),
                target: target.clone(),
                error: error.clone(),
            };
            self.h.core.queue.push(false, lost);
        }
        self.h.update(|st| {
            st.link = UpsLink::Failed(error);
            st.target = target;
            st.password_set = !s.password.is_empty();
        });
    }
}

/// How long a stopping service goes on storing what is queued.
const DRAIN: Duration = Duration::from_secs(3);
/// How long the service waits for that: [`DRAIN`], and the time to notice the stop.
const STOP_WAIT: Duration = Duration::from_millis(3500);

/// Which UPS reported a charge before, as far as the database told ([`STATE_CHARGE`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChargeOf {
    /// Not read yet, or it could not be: any UPS may have.
    Unread,
    /// This one ([`target_of`]), or none.
    Known(Option<String>),
    /// This one, but it could not be written yet.
    Unsaved(String),
    /// Another UPS answers now, and the record of the one before could not be deleted.
    Stale,
}

/// Stores what the poller and the countdown report: event list, notifications, history,
/// calibration, self-tests. All of it may wait for the database, and nobody waits for it.
struct Recorder {
    app: Arc<App>,
    h: UpsHandle,
    sampler: HistorySampler,
    last_status: Option<String>,
    lost_reported: bool,
    last_prune: i64,
    last_test_value: Option<String>,
    /// A scheduled test that started and has not reported yet: (when, full test).
    sched_pending: Option<(i64, bool)>,
    /// A due scheduled test that waits for the battery to charge. In memory only: after a
    /// restart a test that is still due is held back again, also when the first reading has no
    /// charge (`charge_of`).
    sched_gate: SelfTestGate,
    /// The UPS ([`target_of`]) the held-back test belongs to.
    gate_target: String,
    charge_of: ChargeOf,
    /// Look again once the UPS is back on mains (and once at start).
    calib_check: bool,
}

fn record_thread(app: Arc<App>, h: UpsHandle, stop: &watch::Receiver<bool>, retry: Duration, _recording: Recording) {
    let mut r = Recorder::new(app, h);
    let rt = loop {
        match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => break rt,
            Err(e) => log::error!("ups: the recorder cannot start: {e}"),
        }
        std::thread::sleep(Duration::from_secs(1));
        if stopping(stop) {
            return;
        }
    };
    let what = "the recorder";
    guarded(what, || r.load());
    let mut until: Option<Instant> = None;
    let mut tried: Option<Instant> = None;
    loop {
        if stopping(stop) {
            let until = *until.get_or_insert_with(|| Instant::now() + DRAIN);
            if Instant::now() >= until {
                break;
            }
        } else {
            let wanted = r.h.core.settings().is_none() || r.h.core.password_unread.load(Ordering::SeqCst);
            if wanted && tried.is_none_or(|t| t.elapsed() >= retry) {
                tried = Some(Instant::now());
                guarded(what, || rt.block_on(r.app.publish_ups(&r.h)));
            }
        }
        let wait = if until.is_some() { Duration::ZERO } else { RECORD_TICK };
        match r.h.core.queue.next(wait) {
            // A panic loses this one record.
            Some(record) => {
                guarded(what, || rt.block_on(r.record(record)));
                r.h.core.queue.done();
            }
            None if until.is_some() => break,
            None => {}
        }
    }
}

impl Recorder {
    fn new(app: Arc<App>, h: UpsHandle) -> Self {
        Self {
            app,
            h,
            sampler: HistorySampler::default(),
            last_status: None,
            lost_reported: false,
            last_prune: 0,
            last_test_value: None,
            sched_pending: None,
            sched_gate: SelfTestGate::default(),
            gate_target: String::new(),
            charge_of: ChargeOf::Unread,
            calib_check: true,
        }
    }

    async fn notify(&self, at: i64, target: &str, sev: Severity, title: impl Into<String>, body: String, key: &str) {
        notify(&self.app, at, target, sev, title.into(), body, key).await;
    }

    fn event(&self, at: i64, level: &str, text: impl Into<String>) {
        log_event(&self.app, &self.h, at, level, text);
    }

    /// What was recorded before the service started.
    fn load(&mut self) {
        self.load_charge();
        if self.charge_of == ChargeOf::Unread {
            warn!("ups: the record of the UPS that reported a charge could not be read; it is written anew");
        }
        let app = &self.app;
        let mut stored: nlm_core::ups::UpsSelfTest = app
            .secret(STATE_SELF_TEST)
            .and_then(|v| serde_json::from_slice(&v).ok())
            .unwrap_or_default();
        let events: Vec<nlm_core::ups::UpsLogEntry> = app
            .secret(STATE_EVENTS)
            .and_then(|v| serde_json::from_slice(&v).ok())
            .unwrap_or_default();
        // Nothing stored (older versions, or lost): the last result from the event list or
        // the notification center.
        if stored.last_at.is_none() {
            if let Some(found) = recover_self_test(app, &events) {
                info!("ups: last self-test recovered from the records: {}", found.last_result);
                if let Ok(j) = serde_json::to_vec(&found) {
                    let _ = app.set_secret(STATE_SELF_TEST, Some(&j));
                }
                stored = found;
            }
        }
        // Runtime learned from real discharges; the first time, from the whole history (the
        // recorded outage is in it).
        let calib: Option<RuntimeCalibration> = app
            .secret(STATE_CALIBRATION)
            .and_then(|v| serde_json::from_slice(&v).ok())
            .or_else(|| {
                let all = app
                    .store()
                    .ups_history(now() - RETENTION_DAYS as i64 * 86_400, usize::MAX)
                    .ok()?;
                let c = RuntimeCalibration::from_history(&all)?;
                info!("ups: runtime calibrated from the history ({} discharges)", c.discharges);
                save_calibration(app, &c);
                Some(c)
            });
        let power = self.h.core.power.capabilities();
        self.h.update(|s| {
            s.power = power;
            s.self_test = stored;
            // Through `log`: an older version stored them without a limit.
            for e in events {
                s.log(e.ts, &e.level, e.text);
            }
        });
        if let Some(c) = calib {
            self.h.set_calibration(c);
        }
    }

    async fn record(&mut self, r: Record) {
        let (skipped, lost) = self.h.core.queue.gaps();
        if skipped > 0 {
            warn!("ups: the recorder is behind; {skipped} history samples left out");
        }
        if lost > 0 {
            self.event(
                now(),
                "warning",
                format!("資料庫停頓過久，{lost} 筆較早的 UPS 紀錄未儲存"),
            );
        }
        match r {
            Record::Effect(e) => {
                self.event(e.at, e.level, e.event);
                let target = self.h.core.status().target.clone();
                self.notify(e.at, &target, e.severity, e.title, e.body, e.key).await;
                if let Some(d) = e.done {
                    let _ = d.send(());
                }
            }
            Record::Connected { at, target } => self.event(at, "info", format!("已連線到 {target}")),
            Record::Lost { at, target, error } => {
                if !self.lost_reported {
                    warn!("ups: {target}: {error}");
                    let title = "無法連線到 UPS（NUT 伺服器）";
                    self.notify(at, &target, Severity::Warning, title, error.clone(), "link")
                        .await;
                    self.lost_reported = true;
                    self.event(at, "warning", format!("無法連線：{error}"));
                }
            }
            Record::Reconfigured => self.sampler = HistorySampler::default(),
            Record::Off => self.last_status = None,
            // Kept as "nothing learned before now", whether or not the UPS is on.
            Record::ResetCalibration { at } => {
                let c = RuntimeCalibration::reset_at(at);
                save_calibration(&self.app, &c);
                self.h.set_calibration(c);
                self.event(at, "info", "已清除依實際放電學得的剩餘時間");
            }
            Record::Reading(r) => {
                #[cfg(test)]
                self.h.core.faults.record.trip();
                self.reading(*r).await;
            }
        }
    }

    async fn reading(&mut self, r: Reading) {
        let t = r.at;
        let target = target_of(&r.settings.cfg);
        let mut v = values(&r.data);
        v.runtime_calibrated = r.estimate;
        if self.lost_reported {
            self.notify(t, &target, Severity::Info, "UPS 連線已恢復", describe(&v), "link-back")
                .await;
            self.lost_reported = false;
            self.event(t, "info", "UPS 連線已恢復");
        }
        self.identity(t, &v);
        // Before the self-tests, which ask for it.
        self.note_charge(&target, v.battery_charge);
        self.self_tests(t, &target, &r.settings.cfg, &v, r.test).await;
        self.status_changes(t, &target, &v, r.test.running).await;
        self.history(t, &r.settings.cfg.ups_name, &r.data, &v);
    }

    /// The records (events, last self-test, whether it reports a charge) belong to one UPS:
    /// cleared only when another one answers, never when the connection or settings change.
    /// A driver that has not read the UPS yet may know the model and not the serial number, so
    /// only a reading that tells about the power counts.
    fn identity(&mut self, t: i64, v: &UpsValues) {
        if !power_known(&v.status) {
            return;
        }
        let Some(id) = v.identity() else { return };
        match load_identity(&self.app) {
            Some(known) if known.id == id => {}
            Some(known) => {
                info!("ups: replaced ({} → {id}); records cleared", known.id);
                let _ = self.app.set_secret(STATE_SELF_TEST, None);
                let _ = self.app.set_secret(STATE_EVENTS, None);
                self.forget_charge();
                self.sched_gate = SelfTestGate::default();
                save_identity(&self.app, &Identity { id, since: t });
                self.h.update(|s| {
                    s.events.clear();
                    s.self_test = nlm_core::ups::UpsSelfTest {
                        running_since: s.self_test.running_since,
                        ..Default::default()
                    };
                });
                self.last_test_value = None;
                self.event(t, "info", "偵測到更換 UPS，舊的事件與自我測試紀錄已清除");
            }
            // First time: the records so far are this UPS's.
            None => save_identity(&self.app, &Identity { id, since: 0 }),
        }
    }

    async fn self_tests(&mut self, t: i64, target: &str, cfg: &UpsConfig, v: &UpsValues, test: Testing) {
        // Scheduled self-test: on mains only, never during a shutdown countdown or while
        // another test runs. The reading may be old by now; what counts is the state now.
        let sched = cfg.self_test;
        if !sched.enabled {
            self.sched_gate = SelfTestGate::default();
        } else if self.sched_pending.is_none() && !v.on_battery() && self.h.may_test() {
            let t = now();
            if self.test_due(target, &sched, t, crate::forward::utc_offset()) {
                // Recorded first: a failure is not retried every poll.
                let _ = self.app.set_secret(STATE_SELF_TEST_RUN, Some(t.to_string().as_bytes()));
                info!("ups: scheduled self-test ({})", sched.command());
                match send_command(&self.app, Some(sched.command()), Some(&self.h)).await {
                    Ok(_) => self.sched_pending = Some((t, sched.deep)),
                    Err(e) => {
                        warn!("ups: scheduled self-test could not start: {e}");
                        let title = "UPS 排程自我測試無法啟動";
                        let body = format!("指令 {}：{e}", sched.command());
                        self.notify(t, target, Severity::Warning, title, body, "selftest-start")
                            .await;
                        self.event(t, "warning", format!("排程自我測試無法啟動（{e}）"));
                    }
                }
            }
        }
        // Started but no result in time: that is a warning too.
        if let Some((at, deep)) = self.sched_pending {
            let limit = if deep { 4 * 3600 } else { 15 * 60 };
            if t - at > limit {
                self.sched_pending = None;
                let title = "UPS 排程自我測試沒有回報結果";
                let body = format!(
                    "已於 {} 分鐘前開始，UPS 仍未回報結果（ups.test.result）。",
                    (t - at) / 60
                );
                self.notify(t, target, Severity::Warning, title, body, "selftest-silent")
                    .await;
                self.event(t, "warning", "排程自我測試沒有回報結果");
            }
        }
        // Keep the result NUT shows only for a while.
        let raw = v.var("ups.test.result").unwrap_or("").to_string();
        if self.last_test_value.as_deref() == Some(raw.as_str()) {
            return;
        }
        let first = self.last_test_value.is_none();
        self.last_test_value = Some(raw.clone());
        // At start-up, a result already stored is not a new one.
        if !nlm_core::ups::final_test_result(&raw) || (first && self.h.status().self_test.last_result == raw) {
            return;
        }
        let st = nlm_core::ups::UpsSelfTest {
            last_result: raw.clone(),
            last_at: Some(t),
            running_since: None,
        };
        if let Ok(j) = serde_json::to_vec(&st) {
            let _ = self.app.set_secret(STATE_SELF_TEST, Some(&j));
        }
        let (sev, level, title) = match st.outcome() {
            "passed" => (Severity::Info, "info", "UPS 自我測試通過"),
            "warning" => (Severity::Warning, "warning", "UPS 自我測試有警告"),
            // Anything but "passed" is an alert.
            "aborted" => (Severity::Warning, "warning", "UPS 自我測試已中止"),
            _ => (Severity::Error, "error", "UPS 自我測試失敗"),
        };
        info!("ups: self-test result: {raw}");
        self.notify(t, target, sev, title, format!("結果：{raw}"), "selftest")
            .await;
        self.event(t, level, format!("{title}（{raw}）"));
        // Over, unless another one was started since this reading.
        let _ = self
            .h
            .test_started
            .compare_exchange(test.started, 0, Ordering::SeqCst, Ordering::SeqCst);
        self.sched_pending = None;
        self.h.update(|s| {
            s.self_test = nlm_core::ups::UpsSelfTest {
                running_since: s.self_test.running_since,
                ..st
            }
        });
    }

    /// Whether the scheduled test of `target`, the UPS of a reading, starts now (`t`;
    /// `offset`: seconds east of UTC).
    fn test_due(&mut self, target: &str, sched: &SelfTestSchedule, t: i64, offset: i64) -> bool {
        // The command goes to the UPS in the settings: not while they are already about another.
        let watched = self.h.core.settings().is_some_and(|s| target_of(&s.cfg) == target);
        // The charge as of now, like the rest of the state. The reading may be older, and from
        // another UPS.
        let live = {
            let st = self.h.core.status();
            (st.link == UpsLink::Connected && st.target == target)
                .then(|| st.values.as_ref().and_then(|v| v.battery_charge))
        };
        let Some(charge) = live.filter(|_| watched) else {
            return false;
        };
        if self.gate_target != target {
            self.gate_target = target.to_string();
            self.sched_gate = SelfTestGate::default();
        }
        let reported = self.charge_reported(target);
        self.scheduled(sched, t, offset, charge, reported)
    }

    /// Whether `target` reported a charge before; also when nobody can tell.
    fn charge_reported(&self, target: &str) -> bool {
        match &self.charge_of {
            ChargeOf::Unread => true,
            ChargeOf::Known(of) => of.as_deref() == Some(target),
            ChargeOf::Unsaved(of) => of == target,
            ChargeOf::Stale => false,
        }
    }

    fn load_charge(&mut self) {
        let read = crate::app::read_secret(&self.app.store(), STATE_CHARGE);
        self.charge_of = match read.map(|v| v.map(String::from_utf8).transpose()) {
            Ok(Ok(of)) => ChargeOf::Known(of),
            _ => ChargeOf::Unread,
        };
    }

    fn store_charge(&self, target: Option<&str>) -> Result<(), String> {
        #[cfg(test)]
        if self.h.core.faults.charge_unwritable.load(Ordering::SeqCst) {
            return Err("not writable".into());
        }
        self.app.set_secret(STATE_CHARGE, target.map(str::as_bytes))
    }

    /// Notes that `target` reports a charge: written when it is not the UPS on record. When
    /// that fails it is in effect all the same, and the next reading with a charge tries again.
    fn note_charge(&mut self, target: &str, charge: Option<f64>) {
        match self.charge_of {
            ChargeOf::Unread => self.load_charge(),
            ChargeOf::Stale => self.forget_charge(),
            ChargeOf::Known(_) | ChargeOf::Unsaved(_) => {}
        }
        let known = matches!(&self.charge_of, ChargeOf::Known(Some(of)) if of == target);
        if known || !nlm_core::ups::charge_reported(charge) {
            return;
        }
        if self.store_charge(Some(target)).is_ok() {
            self.charge_of = ChargeOf::Known(Some(target.to_string()));
        } else if self.charge_of != ChargeOf::Unread {
            self.charge_of = ChargeOf::Unsaved(target.to_string());
        }
    }

    /// Another UPS answers: what the one before reported says nothing about it.
    fn forget_charge(&mut self) {
        self.charge_of = match self.store_charge(None) {
            Ok(()) => ChargeOf::Known(None),
            Err(_) => ChargeOf::Stale,
        };
    }

    /// One that waited for the charge all its make-up time is not run: an event, once, and no
    /// notification. `reported`: see [`SelfTestGate::step`].
    fn scheduled(
        &mut self,
        sched: &SelfTestSchedule,
        t: i64,
        offset: i64,
        charge: Option<f64>,
        reported: bool,
    ) -> bool {
        let last = self
            .app
            .secret(STATE_SELF_TEST_RUN)
            .and_then(|b| String::from_utf8_lossy(&b).trim().parse::<i64>().ok());
        match self.sched_gate.step(sched, last, t, offset, charge, reported) {
            SelfTestStep::Start => true,
            SelfTestStep::GaveUp => {
                info!("ups: scheduled self-test not run: the charge stayed low or was not reported");
                let text = format!(
                    "排程自我測試未執行：排定時間後 {} 小時內，UPS 未回報電量或電量未達 {}%",
                    nlm_core::ups::SELF_TEST_GRACE_SECS / 3600,
                    nlm_core::ups::SELF_TEST_MIN_CHARGE
                );
                self.event(t, "warning", text);
                false
            }
            SelfTestStep::Idle | SelfTestStep::Wait => false,
        }
    }

    /// Status changes → event list and notifications.
    async fn status_changes(&mut self, t: i64, target: &str, v: &UpsValues, testing: bool) {
        let Some(prev) = self.last_status.replace(v.status.clone()) else {
            return;
        };
        // Every change goes to the event list, like WinNUT shows it.
        if prev.trim() != v.status.trim() {
            let level = nlm_core::ups::status_change_level(&prev, &v.status);
            let text = nlm_core::ups::status_change_text(&prev, &v.status, true);
            self.event(t, if testing && level == "warning" { "info" } else { level }, text);
        }
        for ev in transition(&prev, &v.status) {
            // A battery test switches to battery on purpose: an event, no alarm.
            if testing && matches!(ev, UpsEvent::PowerLost | UpsEvent::PowerRestored) {
                let text = if ev == UpsEvent::PowerLost {
                    "電池測試：改用電池供電"
                } else {
                    "電池測試：回到市電"
                };
                self.event(t, "info", text);
                continue;
            }
            let (sev, title, key) = match ev {
                UpsEvent::PowerLost => (Severity::Warning, "市電中斷，UPS 改用電池供電", "power-lost"),
                UpsEvent::PowerRestored => (Severity::Notice, "市電恢復", "power-back"),
                UpsEvent::LowBattery => (Severity::Error, "UPS 電池電量低", "lb"),
                UpsEvent::ReplaceBattery => (Severity::Warning, "UPS 需要更換電池", "rb"),
                UpsEvent::ForcedShutdown => (Severity::Critical, "NUT 伺服器要求關機（FSD）", "fsd"),
                UpsEvent::Changed => continue,
            };
            self.notify(t, target, sev, title, describe(v), key).await;
            let level = match sev {
                Severity::Info | Severity::Notice => "info",
                Severity::Warning => "warning",
                _ => "error",
            };
            self.event(t, level, title);
        }
    }

    fn history(&mut self, t: i64, ups_name: &str, data: &UpsData, v: &UpsValues) {
        if self.sampler.should_store(t as f64, data) {
            let s = UpsSample {
                ts: t,
                status: v.status.clone(),
                input_voltage: v.input_voltage,
                output_voltage: v.output_voltage,
                load: v.load,
                charge: v.battery_charge,
            };
            match self.app.store().insert_ups_sample(ups_name, &s) {
                Ok(()) => self.sampler.stored(t as f64, data),
                Err(e) => warn!("ups: storing history failed: {e}"),
            }
        }
        if v.on_battery() {
            self.calib_check = true;
        } else if self.calib_check {
            self.calib_check = false;
            let recent = self
                .app
                .store()
                .ups_history(t - CALIBRATION_LOOKBACK, usize::MAX)
                .unwrap_or_default();
            let mut c = self.h.core.calibration().unwrap_or_default();
            if c.update_from(&recent) {
                save_calibration(&self.app, &c);
                let full = c.estimate(100.0, v.load.unwrap_or(0.0)).unwrap_or(0.0);
                info!(
                    "ups: runtime calibrated again (k = {:.0}, {} discharges)",
                    c.k, c.discharges
                );
                let text = format!("已依實際放電重新估計剩餘時間：滿電、目前負載約 {:.0} 分鐘", full / 60.0);
                self.event(t, "info", text);
                self.h.set_calibration(c);
            }
        }
        if t - self.last_prune > 86_400 {
            let _ = self.app.store().prune_ups_history(t - RETENTION_DAYS as i64 * 86_400);
            // Past a week the charts show no finer detail than half an hour.
            let thinned = self
                .app
                .store()
                .compact_ups_history(t - COMPACT_AFTER_DAYS * 86_400, COMPACT_BUCKET_SECS);
            match thinned {
                Ok(0) => {}
                Ok(n) => info!("ups: history older than {COMPACT_AFTER_DAYS} days thinned ({n} rows)"),
                Err(e) => warn!("ups: thinning the history failed: {e}"),
            }
            self.last_prune = t;
        }
    }
}

/// Connects with the given settings, checks the login and lists the server's UPS.
pub async fn test(host: &str, port: u16, ups: &str, user: &str, password: &str) -> Result<Vec<String>, String> {
    let host = host.trim();
    if host.is_empty() {
        return Err("enter the NUT server address (on a direct link: the NAS, e.g. 192.168.137.92)".into());
    }
    let mut c = NutClient::new(NutConfig {
        host: host.to_string(),
        port,
        username: (!user.is_empty()).then(|| user.to_string()),
        password: (!password.is_empty()).then(|| password.to_string()),
    });
    tokio::time::timeout(POLL_TIMEOUT, c.connect())
        .await
        .map_err(|_| {
            format!(
                "connecting to {host}:{port} timed out. On a QNAP: Control Panel → External Device → UPS → \
                 enable the network UPS master and add this PC's address to the allowed IP list"
            )
        })?
        .map_err(|e| e.to_string())?;
    let names = c.list_ups_names().await.map_err(|e| e.to_string())?;
    if !ups.is_empty() {
        if !names.iter().any(|n| n == ups) {
            let _ = c.disconnect().await;
            return Err(format!(
                "no UPS named {ups} on the server (found: {})",
                names.join(", ")
            ));
        }
        c.get_ups_data(ups).await.map_err(|e| e.to_string())?;
        if !user.is_empty() {
            if let Some(code) = c.check_login(ups).await.map_err(|e| e.to_string())? {
                return Err(format!("login refused: {code}"));
            }
            return Ok(names);
        }
    }
    let _ = c.disconnect().await;
    Ok(names)
}

/// Hosts with an open NUT port (3493) in `prefix`.1–254 (e.g. "192.168.137").
pub async fn scan(prefix: &str) -> Result<Vec<String>, String> {
    let octets: Vec<&str> = prefix.split('.').collect();
    if octets.len() != 3 || !octets.iter().all(|o| o.parse::<u8>().is_ok()) {
        return Err("prefix must look like 192.168.137".into());
    }
    let sem = Arc::new(tokio::sync::Semaphore::new(32));
    let mut tasks = Vec::new();
    for i in 1..=254u8 {
        let ip = format!("{prefix}.{i}");
        let sem = sem.clone();
        tasks.push(tokio::spawn(async move {
            let _p = sem.acquire().await.ok()?;
            match tokio::time::timeout(
                Duration::from_millis(900),
                tokio::net::TcpStream::connect((ip.as_str(), 3493)),
            )
            .await
            {
                Ok(Ok(_)) => Some(ip),
                _ => None,
            }
        }));
    }
    let mut found = Vec::new();
    for t in tasks {
        if let Ok(Some(ip)) = t.await {
            found.push(ip);
        }
    }
    found.sort_by_key(|ip| ip.rsplit('.').next().and_then(|x| x.parse::<u8>().ok()));
    Ok(found)
}

/// Commands the configured UPS offers (LIST CMD), or runs one (INSTCMD).
pub async fn commands(app: &App, run: Option<&str>) -> Result<Vec<String>, String> {
    send_command(app, run, None).await
}

/// `scheduled`: a scheduled self-test, which does not go out while a shutdown is being decided.
async fn send_command(app: &App, run: Option<&str>, scheduled: Option<&UpsHandle>) -> Result<Vec<String>, String> {
    let (cfg, password) = app.ups_access().await;
    if !cfg.enabled {
        return Err("UPS monitoring is off".into());
    }
    let password = password?;
    let mut c = NutClient::new(NutConfig {
        host: cfg.host.clone(),
        port: cfg.port,
        username: (!cfg.username.is_empty()).then(|| cfg.username.clone()),
        password: (!password.is_empty()).then_some(password),
    });
    c.connect().await.map_err(|e| e.to_string())?;
    let r = match run {
        Some(cmd) => {
            if !nlm_core::ups::is_command_name(cmd) {
                return Err("invalid command".into());
            }
            // Asked just before it goes out.
            if scheduled.is_some_and(|h| h.busy()) {
                let _ = c.disconnect().await;
                return Err("not during a shutdown countdown or on battery".into());
            }
            info!("ups: INSTCMD {} {cmd}", cfg.ups_name);
            let r = c.run_instant_cmd(&cfg.ups_name, cmd).await.map(|_| Vec::new());
            if r.is_ok() && (cmd.starts_with("test.battery.start") || cmd.starts_with("calibrate.start")) {
                if let Some(u) = app.ups_handle() {
                    u.test_started();
                    let text = if cmd.contains("deep") || cmd.starts_with("calibrate") {
                        "已開始完整電池測試"
                    } else {
                        "已開始電池測試"
                    };
                    log_event(app, &u, now(), "info", text);
                }
            }
            r
        }
        // The names are the server's text: only plain command names reach the control center.
        None => c
            .list_ups_commands(&cfg.ups_name)
            .await
            .map(|v| v.into_iter().filter(|n| nlm_core::ups::is_command_name(n)).collect()),
    }
    .map_err(|e| e.to_string());
    let _ = c.disconnect().await;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// With a learned calibration the shutdown check uses the shorter of the UPS's estimate
    /// and the learned one (seen: UPS 40 min, real 30); without one, the UPS's.
    #[test]
    fn shutdown_uses_the_shorter_runtime() {
        let data = UpsData {
            battery_charge: Some(100.0),
            battery_runtime: Some(2400.0),
            ups_load: Some(15.0),
            ..Default::default()
        };
        let c = RuntimeCalibration {
            k: 18.0, // 18 × 100 / 15 = 120 s
            discharges: 1,
            last_at: 1,
        };
        let (d, est) = calibrated(&data, Some(&c));
        assert_eq!(est, Some(120.0));
        assert_eq!(d.battery_runtime, Some(120.0));
        // The UPS's own estimate when it is shorter.
        let generous = RuntimeCalibration { k: 1800.0, ..c };
        assert_eq!(calibrated(&data, Some(&generous)).0.battery_runtime, Some(2400.0));
        // No UPS estimate: the learned one.
        let none = UpsData {
            battery_runtime: None,
            ..data.clone()
        };
        assert_eq!(calibrated(&none, Some(&c)).0.battery_runtime, Some(120.0));
        // Nothing learned: unchanged.
        let (same, est) = calibrated(&data, None);
        assert_eq!((same.battery_runtime, est), (Some(2400.0), None));
    }

    /// The state of a UPS whose server sends as much as it can still fits a frame, with every
    /// event entry as long as it gets.
    #[test]
    fn the_largest_state_fits_a_frame() {
        for junk in ["\u{1}", "'", "\u{1F4BE}"] {
            let value = junk.repeat(8000 / junk.len());
            let mut text = format!("VAR ups ups.status \"OB {value}\"\n");
            for i in 0..4000 {
                text.push_str(&format!("VAR ups a.{i:04} \"{value}\"\n"));
            }
            let v = values(&nlm_nut::parser::parse_list_vars(&text, "ups"));
            assert!(v.on_battery());
            let mut st = UpsStatus {
                values: Some(v),
                ..Default::default()
            };
            for i in 0..300 {
                st.log(i, "info", value.clone());
            }
            let size = serde_json::to_vec(&Event::Ups(Box::new(st))).unwrap().len();
            assert!(size < nlm_ipc::MAX_FRAME / 4, "{size}");
        }
    }

    /// The identity an older version stored as it was received is still the same UPS.
    #[tokio::test]
    async fn an_identity_stored_uncleaned_is_the_same_ups() {
        let dir = std::env::temp_dir().join(format!("nlm-ups-id-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let line = "VAR ups ups.serial \"A\u{1}B\"\n";
        let v = values(&nlm_nut::parser::parse_list_vars(line, "ups"));
        save_identity(
            &app,
            &Identity {
                id: "serial:A\u{1}B".into(),
                since: 5,
            },
        );
        assert_eq!(load_identity(&app).map(|i| i.id), v.identity());
    }

    /// A NUT server answering LIST UPS / LIST VAR from a shared status string.
    async fn fake_nut(status: Arc<Mutex<(String, f64)>>) -> u16 {
        fake_nut_with(status, Default::default(), Default::default()).await
    }

    /// Run once by the server after it got a request for the values, before it answers.
    type BeforeAnswer = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

    /// Every line a server received.
    type Said = Arc<Mutex<Vec<String>>>;

    async fn fake_nut_with(status: Arc<Mutex<(String, f64)>>, before: BeforeAnswer, said: Said) -> u16 {
        // On its own thread: it answers while a test blocks the runtime.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let port = l.local_addr().unwrap().port();
        let serve = async move {
            let l = tokio::net::TcpListener::from_std(l).unwrap();
            loop {
                let (s, _) = l.accept().await.unwrap();
                let (status, before, said) = (status.clone(), before.clone(), said.clone());
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        said.lock().unwrap().push(line.clone());
                        let answer = if line == "LIST UPS" {
                            "BEGIN LIST UPS\nUPS ups \"test\"\nEND LIST UPS\n".to_string()
                        } else if line.starts_with("LIST VAR ups") {
                            let (st, charge) = status.lock().unwrap().clone();
                            let hook = if st.starts_with("OL") {
                                before.lock().unwrap().take()
                            } else {
                                None
                            };
                            if let Some(f) = hook {
                                f();
                            }
                            match st.as_str() {
                                "DOWN" => break,
                                "HANG" => std::future::pending::<()>().await,
                                _ => {}
                            }
                            // Not a number: a UPS that reports no charge.
                            let charge = if charge.is_nan() {
                                String::new()
                            } else {
                                format!("VAR ups battery.charge \"{charge}\"\n")
                            };
                            format!(
                                "BEGIN LIST VAR ups\nVAR ups ups.status \"{st}\"\n{charge}VAR ups battery.runtime \"900\"\nVAR ups input.voltage \"230\"\nVAR ups ups.load \"20\"\nEND LIST VAR ups\n"
                            )
                        } else if line.starts_with("LOGOUT") {
                            break;
                        } else {
                            "OK\n".to_string()
                        };
                        if w.write_all(answer.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        };
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(serve);
        });
        port
    }

    /// The last self-test comes back from the records when nothing was stored.
    #[tokio::test]
    async fn self_test_is_recovered_from_the_records() {
        let dir = std::env::temp_dir().join(format!("nlm-ups-st-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        assert_eq!(recover_self_test(&app, &[]), None);
        // From a notification.
        notify(
            &app,
            now(),
            "ups@nas",
            Severity::Info,
            "UPS 自我測試通過".into(),
            "結果：Done and passed".into(),
            "selftest",
        )
        .await;
        let st = recover_self_test(&app, &[]).unwrap();
        assert_eq!(st.last_result, "Done and passed");
        assert!(st.last_at.is_some());
        // A newer one in the event list wins.
        let ev = nlm_core::ups::UpsLogEntry {
            ts: st.last_at.unwrap() + 100,
            level: "warning".into(),
            text: "UPS 自我測試有警告（Done and warning）".into(),
        };
        let st = recover_self_test(&app, std::slice::from_ref(&ev)).unwrap();
        assert_eq!((st.last_result.as_str(), st.outcome()), ("Done and warning", "warning"));
        // After a UPS replacement, the old UPS's results are not brought back.
        save_identity(
            &app,
            &Identity {
                id: "serial:NEW".into(),
                since: ev.ts + 1,
            },
        );
        assert_eq!(recover_self_test(&app, &[ev]), None);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn polls_reports_and_counts_down() {
        let dir = std::env::temp_dir().join(format!("nlm-ups-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let state = Arc::new(Mutex::new(("OL".to_string(), 100.0)));
        let port = fake_nut(state.clone()).await;
        assert_eq!(test("127.0.0.1", port, "ups", "", "").await.unwrap(), ["ups"]);
        assert!(test("127.0.0.1", port, "other", "", "")
            .await
            .unwrap_err()
            .contains("no UPS named other"));
        let mut cfg = app.config().await;
        cfg.ups = UpsConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port,
            poll_secs: 1,
            shutdown: nlm_core::ups::ShutdownPolicy {
                enabled: true,
                battery_percent: 50,
                delay_secs: 30,
                ..Default::default()
            },
            ..Default::default()
        };
        let r = app.handle(nlm_ipc::Request::SetConfig(cfg), true).await;
        assert!(matches!(r, nlm_ipc::Response::Ok), "{r:?}");
        let (_tx, rx) = watch::channel(false);
        let h = start(app.clone(), rx);
        let wait = |pred: &dyn Fn(&UpsStatus) -> bool| {
            for _ in 0..80 {
                if pred(&h.status()) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        };
        // The poll loop runs on the runtime; give it time between checks.
        for _ in 0..40 {
            if h.status().link == UpsLink::Connected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(h.status().link, UpsLink::Connected, "{:?}", h.status());
        // Power lost with a low battery: notification and countdown.
        *state.lock().unwrap() = ("OB DISCHRG".into(), 40.0);
        h.nudge();
        for _ in 0..40 {
            if h.status().countdown.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let c = h.status().countdown.expect("countdown");
        assert_eq!(c.action, StopAction::Shutdown);
        // Cancelled by the user: stays off while on battery.
        h.cancel_shutdown().unwrap();
        for _ in 0..40 {
            if h.status().countdown.is_none() && h.status().cancelled {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            h.status().countdown.is_none() && h.status().cancelled,
            "{:?}",
            h.status()
        );
        let _ = wait;
        // The notifications are written by a task of their own.
        for _ in 0..40 {
            if h.status().events.iter().any(|e| e.text.contains("取消了")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let Some(nlm_ipc::Response::Notifications(list)) =
            Some(app.handle(nlm_ipc::Request::List(Default::default()), false).await)
        else {
            panic!()
        };
        let titles: Vec<&str> = list.iter().map(|n| n.title.as_str()).collect();
        assert!(titles.iter().any(|t| t.contains("市電中斷")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("秒後關機")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("已取消")), "{titles:?}");
        assert!(app.store().ups_stats(0).unwrap().samples >= 2);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stands in for [`SystemPower`] in every test: notes what would have been done.
    #[derive(Clone, Default)]
    pub(super) struct FakePower {
        stops: Arc<Mutex<Vec<StopAction>>>,
        fails: Arc<AtomicBool>,
        panics: Arc<AtomicBool>,
        aborted: Arc<AtomicBool>,
    }

    impl Power for FakePower {
        fn capabilities(&self) -> PowerCapabilities {
            PowerCapabilities::default()
        }
        fn stop(&self, action: StopAction, _message: &str) -> Result<(), String> {
            self.stops.lock().unwrap().push(action);
            assert!(!self.panics.load(Ordering::SeqCst), "a panic made by the test");
            if self.fails.load(Ordering::SeqCst) {
                return Err("refused by the test".into());
            }
            Ok(())
        }
        fn abort(&self) {
            self.aborted.store(true, Ordering::SeqCst);
        }
    }

    /// Panics once, where the test wants it.
    #[derive(Default)]
    pub(super) struct Fault(AtomicBool);

    impl Fault {
        fn set(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
        pub(super) fn trip(&self) {
            assert!(!self.0.swap(false, Ordering::SeqCst), "a panic made by the test");
        }
    }

    #[derive(Default)]
    pub(super) struct Faults {
        pub(super) recovery: Fault,
        pub(super) poll: Fault,
        pub(super) record: Fault,
        /// The record of the UPS that reported a charge cannot be written or deleted.
        pub(super) charge_unwritable: AtomicBool,
        /// The countdown in seconds instead of the one that is set, which is 10 at least.
        short: Mutex<Option<u64>>,
    }

    impl Faults {
        pub(super) fn hurry(&self, p: ShutdownConfig) -> ShutdownConfig {
            ShutdownConfig {
                delay_seconds: self.short.lock().unwrap().unwrap_or(p.delay_seconds),
                ..p
            }
        }
    }

    /// The service's UPS part with a fake NUT server and fake power actions.
    struct Rig {
        before_answer: BeforeAnswer,
        said: Said,
        app: Arc<App>,
        h: UpsHandle,
        power: FakePower,
        nut: Arc<Mutex<(String, f64)>>,
        dir: std::path::PathBuf,
        _stop: watch::Sender<bool>,
    }

    impl Rig {
        async fn new(name: &str, delay_secs: u32, link_loss: Duration) -> Self {
            let dir = std::env::temp_dir().join(format!("nlm-ups-{name}-{}-{}", std::process::id(), now()));
            std::fs::create_dir_all(&dir).unwrap();
            let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
            let app = App::open(&dir, &key).await.unwrap();
            let nut = Arc::new(Mutex::new(("OL".to_string(), 100.0)));
            let before_answer = BeforeAnswer::default();
            let said = Said::default();
            let port = fake_nut_with(nut.clone(), before_answer.clone(), said.clone()).await;
            let power = FakePower::default();
            let (_stop, rx) = watch::channel(false);
            let timing = Timing {
                tick: Duration::from_millis(20),
                retry: Duration::from_millis(100),
                limits: Limits {
                    link_loss,
                    ..Default::default()
                },
                queue: 32,
            };
            let h = start_with(app.clone(), rx, Box::new(power.clone()), timing);
            app.attach_ups(h.clone());
            let shortest = *nlm_core::ups::ShutdownNumber::DelaySecs.range().start();
            if delay_secs < shortest {
                *h.core.faults.short.lock().unwrap() = Some(delay_secs.into());
            }
            let rig = Self {
                before_answer,
                said,
                app,
                h,
                power,
                nut,
                dir,
                _stop,
            };
            rig.set(|c| {
                *c = UpsConfig {
                    enabled: true,
                    host: "127.0.0.1".into(),
                    port,
                    poll_secs: 1,
                    shutdown: nlm_core::ups::ShutdownPolicy {
                        enabled: true,
                        battery_percent: 50,
                        delay_secs: delay_secs.max(shortest),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            })
            .await;
            rig.until("connected", |s| s.link == UpsLink::Connected).await;
            rig
        }

        async fn set(&self, f: impl FnOnce(&mut UpsConfig)) {
            let mut cfg = self.app.config().await;
            f(&mut cfg.ups);
            let r = self.app.handle(nlm_ipc::Request::SetConfig(cfg), true).await;
            assert!(matches!(r, nlm_ipc::Response::Ok), "{r:?}");
        }

        /// What the UPS says next; "DOWN": the server closes connections, "HANG": no answer.
        fn ups(&self, status: &str, charge: f64) {
            *self.nut.lock().unwrap() = (status.into(), charge);
        }

        async fn until(&self, what: &str, f: impl Fn(&UpsStatus) -> bool) -> UpsStatus {
            for _ in 0..1000 {
                let st = self.h.status();
                if f(&st) {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("not reached: {what}: {:?}", self.h.status());
        }

        async fn send(&self, r: nlm_ipc::Request) -> Result<(), String> {
            match self.app.handle(r, false).await {
                nlm_ipc::Response::Ok => Ok(()),
                nlm_ipc::Response::Error { message, .. } => Err(message),
                other => panic!("{other:?}"),
            }
        }

        fn stops(&self) -> Vec<StopAction> {
            self.power.stops.lock().unwrap().clone()
        }

        /// Whether the server got a line with `text`.
        fn heard(&self, text: &str) -> bool {
            self.said.lock().unwrap().iter().any(|l| l.contains(text))
        }

        /// Title and body of what was stored.
        async fn notifications(&self) -> Vec<(String, String)> {
            let r = self.app.handle(nlm_ipc::Request::List(Default::default()), false).await;
            let nlm_ipc::Response::Notifications(list) = r else {
                panic!("{r:?}")
            };
            list.into_iter().map(|n| (n.title, n.body)).collect()
        }

        /// Waits for a notification whose title contains `text`.
        async fn notified(&self, text: &str) {
            let mut titles = Vec::new();
            for _ in 0..1000 {
                let r = self.app.handle(nlm_ipc::Request::List(Default::default()), false).await;
                let nlm_ipc::Response::Notifications(list) = r else {
                    panic!("{r:?}")
                };
                titles = list.into_iter().map(|n| n.title).collect();
                if titles.iter().any(|t| t.contains(text)) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("no notification {text}: {titles:?}");
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    /// P1 and P4: the server stops answering during the countdown. The poll waits five seconds
    /// for it; the countdown goes on, is published every second and ends on time.
    #[tokio::test]
    async fn the_countdown_does_not_wait_for_the_network() {
        let rig = Rig::new("hang", 3, MINUTE).await;
        let mut events = rig.app.subscribe();
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        let begun = Instant::now();
        rig.ups("HANG", 0.0);
        let mut seen = std::collections::BTreeSet::new();
        // At zero; the action follows its notification, which may take a while to store.
        let mut ended = None;
        while rig.stops().is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(8), "never ran");
            let c = rig.h.status().countdown;
            assert!(c.is_some() || !rig.stops().is_empty(), "gone from the status");
            if c.is_none_or(|c| c.remaining_ms == 0) {
                ended.get_or_insert_with(Instant::now);
            }
            while let Ok(ev) = events.try_recv() {
                if let Event::Ups(st) = ev {
                    if let Some(c) = st.countdown {
                        assert!(c.remaining_ms.div_ceil(1000) == c.remaining_secs);
                        seen.insert(c.remaining_secs);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let took = ended.unwrap_or_else(Instant::now) - begun;
        assert!((2.0..4.0).contains(&took.as_secs_f64()), "{took:?}");
        assert!([1, 2, 3].iter().all(|n| seen.contains(n)), "{seen:?}");
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
        rig.until("the countdown is over", |s| s.countdown.is_none()).await;
        rig.notified("UPS 電量不足：正在關機").await;
    }

    /// P5: on battery with plenty of charge, then the server (the NAS) goes away.
    #[tokio::test]
    async fn losing_the_server_during_an_outage_shuts_down() {
        let rig = Rig::new("lost", 1, Duration::from_millis(400)).await;
        // On mains: nothing, however long it is away.
        rig.ups("DOWN", 0.0);
        rig.until("failed", |s| matches!(s.link, UpsLink::Failed(_))).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert_eq!(rig.h.status().countdown, None);
        rig.ups("OB DISCHRG", 90.0);
        rig.until("on battery", |s| {
            s.link == UpsLink::Connected && s.values.as_ref().is_some_and(|v| v.on_battery())
        })
        .await;
        assert_eq!(rig.h.status().countdown, None);
        rig.ups("DOWN", 0.0);
        let st = rig.until("countdown", |s| s.countdown.is_some()).await;
        assert_eq!(st.countdown.unwrap().reason, CountdownReason::LinkLost);
        rig.until("done", |s| s.countdown.is_none()).await;
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
        rig.notified("停電期間失去 UPS 連線：1 秒後關機").await;
        rig.notified("停電期間失去 UPS 連線：正在關機").await;
        // Forgotten: no second one while the server stays away.
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert_eq!(rig.stops().len(), 1);
    }

    /// The server answers, but its driver has not read the UPS yet: the notifications name the
    /// last reading that says something.
    #[tokio::test]
    async fn a_missing_ups_state_during_an_outage() {
        let rig = Rig::new("no-state", 1, Duration::from_millis(400)).await;
        let says =
            |status: &'static str| move |s: &UpsStatus| s.values.as_ref().is_some_and(|v| v.status.trim() == status);
        rig.set(|c| c.shutdown.on_link_loss = false).await;
        rig.ups("OB DISCHRG", 90.0);
        rig.until("on battery", says("OB DISCHRG")).await;
        rig.ups("WAIT", 12.0);
        rig.until("no state", says("WAIT")).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        // Too late for the FSD.
        rig.ups("FSD WAIT", 12.0);
        rig.until("only FSD", says("FSD WAIT")).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(rig.h.status().countdown, None);
        assert!(rig.stops().is_empty());
        // As a lost connection it counts.
        rig.set(|c| c.shutdown.on_link_loss = true).await;
        let st = rig.until("countdown", |s| s.countdown.is_some()).await;
        assert_eq!(st.countdown.unwrap().reason, CountdownReason::LinkLost);
        for title in ["停電期間失去 UPS 連線：1 秒後關機", "停電期間失去 UPS 連線：正在關機"]
        {
            rig.notified(title).await;
            let r = rig.app.handle(nlm_ipc::Request::List(Default::default()), false).await;
            let nlm_ipc::Response::Notifications(list) = r else {
                panic!("{r:?}")
            };
            let body = &list.iter().find(|n| n.title.contains(title)).unwrap().body;
            assert!(
                body.contains("狀態 OB DISCHRG，電量 90%") && !body.contains("WAIT"),
                "{title}: {body}"
            );
        }
        // The notification comes before the action.
        rig.until("ran", |_| !rig.stops().is_empty()).await;
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
    }

    /// The same right after the reading on battery: the FSD counts at once.
    #[tokio::test]
    async fn a_forced_shutdown_without_ups_state_during_an_outage() {
        let rig = Rig::new("fsd-wait", 1, MINUTE).await;
        rig.set(|c| c.shutdown.on_link_loss = false).await;
        rig.ups("OB DISCHRG", 90.0);
        rig.until("on battery", |s| s.values.as_ref().is_some_and(|v| v.on_battery()))
            .await;
        assert_eq!(rig.h.status().countdown, None);
        rig.ups("FSD WAIT", 90.0);
        let st = rig.until("countdown", |s| s.countdown.is_some()).await;
        assert_eq!(st.countdown.unwrap().reason, CountdownReason::LowBattery);
        rig.notified("UPS 電量不足：正在關機").await;
        // The notification comes before the action.
        rig.until("ran", |_| !rig.stops().is_empty()).await;
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
    }

    /// The UPS still answers during the countdown, but no longer says whether there is power: the
    /// countdown goes on and nobody is told that the power is back.
    #[tokio::test]
    async fn a_state_without_power_does_not_end_the_countdown() {
        let rig = Rig::new("bypass", 3, MINUTE).await;
        rig.ups("OB LB", 90.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        let begun = Instant::now();
        rig.ups("BYPASS", 90.0);
        let st = rig
            .until("bypass", |s| s.values.as_ref().is_some_and(|v| v.status == "BYPASS"))
            .await;
        assert_eq!(st.countdown.map(|c| c.reason), Some(CountdownReason::LowBattery));
        // Until it is at zero; the action follows its notification.
        rig.until("at zero", |s| s.countdown.is_none_or(|c| c.remaining_ms == 0))
            .await;
        let took = begun.elapsed();
        rig.until("done", |s| s.countdown.is_none()).await;
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
        assert!((2.0..4.5).contains(&took.as_secs_f64()), "{took:?}");
        // Stored in order: a "power is back" would be there by now.
        rig.notified("UPS 電量不足：正在關機").await;
        let titles = rig.notifications().await.into_iter().map(|n| n.0).collect::<Vec<_>>();
        assert!(!titles.iter().any(|t| t.contains("電力恢復")), "{titles:?}");
        assert!(!rig.h.status().events.iter().any(|e| e.text.contains("電力恢復")));
    }

    /// Only such readings after one on battery: as a lost connection, with the notifications
    /// about the last reading that told about the power.
    #[tokio::test]
    async fn a_state_without_power_during_an_outage() {
        let rig = Rig::new("bypass-lost", 1, Duration::from_millis(400)).await;
        rig.ups("OB DISCHRG", 90.0);
        rig.until("on battery", |s| s.values.as_ref().is_some_and(|v| v.on_battery()))
            .await;
        rig.ups("OFF LB", 12.0);
        let st = rig.until("countdown", |s| s.countdown.is_some()).await;
        assert_eq!(st.link, UpsLink::Connected);
        assert_eq!(st.countdown.unwrap().reason, CountdownReason::LinkLost);
        for title in ["停電期間失去 UPS 連線：1 秒後關機", "停電期間失去 UPS 連線：正在關機"]
        {
            rig.notified(title).await;
            let all = rig.notifications().await;
            let body = &all.iter().find(|n| n.0.contains(title)).unwrap().1;
            assert!(
                body.contains("狀態 OB DISCHRG，電量 90%") && !body.contains("OFF"),
                "{title}: {body}"
            );
        }
        // The notification comes before the action.
        rig.until("ran", |_| !rig.stops().is_empty()).await;
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
    }

    /// Cancel while the server does not answer: at once, and the action never runs.
    #[tokio::test]
    async fn cancelling_without_a_connection() {
        let rig = Rig::new("cancel", 5, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        rig.ups("HANG", 0.0);
        // The poll loop is waiting for an answer now.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        rig.send(nlm_ipc::Request::CancelShutdown).await.unwrap();
        let st = rig.h.status();
        assert!(st.countdown.is_none() && st.cancelled);
        tokio::time::sleep(Duration::from_millis(5000)).await;
        assert!(rig.stops().is_empty());
        rig.notified("已取消 UPS 自動關機").await;
    }

    /// P3: the action changed during the countdown is the one that runs, also while the poll
    /// waits. P2: switching off ends the countdown and a cancel without waiting for a poll.
    #[tokio::test]
    async fn settings_apply_during_a_countdown() {
        let rig = Rig::new("settings", 30, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        rig.send(nlm_ipc::Request::CancelShutdown).await.unwrap();
        rig.ups("HANG", 0.0);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        rig.set(|c| c.shutdown.enabled = false).await;
        assert!(!rig.h.status().cancelled);
        rig.ups("OB DISCHRG", 40.0);
        rig.set(|c| (c.shutdown.enabled, c.shutdown.delay_secs) = (true, 10))
            .await;
        rig.until("countdown again", |s| s.countdown.is_some()).await;
        rig.ups("HANG", 0.0);
        rig.set(|c| c.shutdown.action = StopAction::Hibernate).await;
        assert_eq!(rig.h.status().countdown.unwrap().action, StopAction::Hibernate);
        rig.until("done", |s| s.countdown.is_none()).await;
        assert_eq!(rig.stops(), [StopAction::Hibernate]);
    }

    /// The action fails: reported, tried once, and not again in every round.
    #[tokio::test]
    async fn a_failing_action_is_reported_and_not_repeated() {
        let rig = Rig::new("fails", 2, MINUTE).await;
        rig.power.fails.store(true, Ordering::SeqCst);
        rig.ups("OB DISCHRG", 40.0);
        rig.notified("UPS 自動關機失敗：無法關機").await;
        // Longer than another countdown.
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
        assert!(rig.h.status().events.iter().any(|e| e.text.contains("無法關機")));
    }

    /// A battery self-test runs on battery on purpose; losing the server then is no outage.
    #[tokio::test]
    async fn losing_the_server_during_a_self_test_does_nothing() {
        let rig = Rig::new("selftest", 0, Duration::from_millis(300)).await;
        rig.h.test_started();
        rig.ups("OB DISCHRG", 90.0);
        rig.until("on battery", |s| s.values.as_ref().is_some_and(|v| v.on_battery()))
            .await;
        rig.ups("DOWN", 0.0);
        rig.until("failed", |s| matches!(s.link, UpsLink::Failed(_))).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(rig.h.status().countdown.is_none() && rig.stops().is_empty());
    }

    /// "Shut down now": any interactive user, only during a countdown, once, with the action
    /// that is set; an error when the action fails, and the countdown goes on.
    #[tokio::test]
    async fn shutdown_now_only_during_a_countdown() {
        use nlm_ipc::Request::{CancelShutdown, ShutdownNow};
        let rig = Rig::new("now", 30, MINUTE).await;
        assert!(rig
            .send(ShutdownNow)
            .await
            .unwrap_err()
            .contains("no shutdown countdown"));
        rig.ups("OB DISCHRG", 90.0);
        rig.until("on battery", |s| s.values.as_ref().is_some_and(|v| v.on_battery()))
            .await;
        assert!(rig.send(ShutdownNow).await.is_err());
        assert!(rig.stops().is_empty());

        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        rig.power.fails.store(true, Ordering::SeqCst);
        assert!(rig.send(ShutdownNow).await.unwrap_err().contains("refused by the test"));
        let left = rig.h.status().countdown.expect("goes on").remaining_secs;
        assert!((20..=30).contains(&left), "{left}");
        rig.power.fails.store(false, Ordering::SeqCst);
        rig.power.stops.lock().unwrap().clear();

        rig.ups("HANG", 0.0);
        rig.set(|c| c.shutdown.action = StopAction::Sleep).await;
        let (a, b, c) = tokio::join!(rig.send(ShutdownNow), rig.send(ShutdownNow), rig.send(CancelShutdown));
        assert!(a.is_ok() && b.is_err(), "{a:?} {b:?}");
        // The cancel came after the decision, so it says that it was too late.
        assert!(c.unwrap_err().contains("too late"));
        assert!(rig.send(ShutdownNow).await.is_err());
        assert_eq!(rig.stops(), [StopAction::Sleep]);
        // After a cancel there is nothing left to run.
        let rig = Rig::new("now-cancelled", 30, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        rig.send(CancelShutdown).await.unwrap();
        assert!(rig.send(ShutdownNow).await.is_err());
        assert!(rig.stops().is_empty());
    }

    /// I1: the power is back and was read; the database then hangs while that is recorded. The
    /// countdown is over all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_recovery_counts_before_it_is_recorded() {
        let rig = Rig::new("recovery", 3, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        // The server takes the database away just before it answers "OL".
        let app = rig.app.clone();
        *rig.before_answer.lock().unwrap() = Some(Box::new(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _held = app.store();
                tx.send(()).unwrap();
                std::thread::sleep(Duration::from_secs(7));
            });
            rx.recv().unwrap();
        }));
        rig.ups("OL CHRG", 45.0);
        // Three seconds of countdown and two for a notification that cannot be stored.
        tokio::time::sleep(Duration::from_millis(6500)).await;
        assert!(rig.stops().is_empty(), "shut down although the power is back");
        assert!(rig.h.status().countdown.is_none());
        rig.notified("已取消自動關機").await;
        assert!(rig.stops().is_empty());
    }

    /// Keeps the database from everyone until dropped, or for `limit`: a deadlock then fails
    /// the test instead of hanging it.
    fn freeze(app: &Arc<App>, limit: Duration) -> std::sync::mpsc::Sender<()> {
        let (tx, held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let app = app.clone();
        std::thread::spawn(move || {
            let _held = app.store();
            tx.send(()).unwrap();
            let _ = released.recv_timeout(limit);
        });
        held.recv().unwrap();
        release
    }

    /// Waits without giving the async thread away, as a request that waits for the database does.
    fn blocking_until(limit: Duration, f: impl Fn() -> bool) -> bool {
        let begun = Instant::now();
        while begun.elapsed() < limit {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        f()
    }

    /// I5: the database hangs, and with it every async thread of the service. The power comes
    /// back: the countdown ends, nothing runs, and everything is recorded in order afterwards.
    ///
    /// The countdown is far longer than the test: with a short one, a busy PC used it up before
    /// the power was back (T-022).
    #[tokio::test]
    async fn a_frozen_database_does_not_hide_the_recovery() {
        let rig = Rig::new("frozen-ol", 600, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        {
            let held = freeze(&rig.app, Duration::from_secs(60));
            let limit = Duration::from_secs(20);
            // A change to record, so that the recording is stuck before the power is back.
            rig.ups("OB DISCHRG LB", 30.0);
            let low = || rig.h.status().values.is_some_and(|v| v.status == "OB DISCHRG LB");
            assert!(blocking_until(limit, low), "not read");
            let recording = || rig.h.core.queue.lock().working;
            assert!(blocking_until(limit, recording), "nothing is being recorded");
            std::thread::sleep(Duration::from_millis(500));
            rig.ups("OL CHRG", 45.0);
            assert!(
                blocking_until(limit, || rig.h.status().countdown.is_none()),
                "still counting"
            );
            // Fails when the database was given back by the time limit: something waited for it.
            assert!(held.send(()).is_ok(), "waited for the database");
        }
        rig.notified("已取消自動關機").await;
        assert!(rig.stops().is_empty());
        let events: Vec<String> = rig.h.status().events.into_iter().map(|e| e.text).collect();
        let at = |t: &str| {
            events
                .iter()
                .position(|e| e.contains(t))
                .unwrap_or_else(|| panic!("{t}: {events:?}"))
        };
        assert!(at("市電中斷") < at("秒後關機"), "{events:?}");
        assert!(at("秒後關機") < at("UPS 電池電量低"), "{events:?}");
        assert!(at("UPS 電池電量低") < at("市電恢復"), "{events:?}");
        assert!(at("市電恢復") < at("已取消自動關機"), "{events:?}");
    }

    /// I5: the database hangs, the power fails, and then the server goes away.
    #[tokio::test]
    async fn a_frozen_database_does_not_hide_a_lost_connection() {
        let rig = Rig::new("frozen-lost", 1, Duration::from_millis(400)).await;
        {
            let _held = freeze(&rig.app, Duration::from_secs(20));
            rig.ups("OB DISCHRG", 90.0);
            let on_battery = || rig.h.status().values.is_some_and(|v| v.on_battery());
            assert!(blocking_until(Duration::from_secs(4), on_battery), "not read");
            rig.ups("DOWN", 0.0);
            let counting = || {
                rig.h
                    .status()
                    .countdown
                    .is_some_and(|c| c.reason == CountdownReason::LinkLost)
            };
            assert!(blocking_until(Duration::from_secs(6), counting), "no countdown");
            assert!(
                blocking_until(Duration::from_secs(6), || !rig.stops().is_empty()),
                "never ran"
            );
        }
        assert_eq!(rig.stops(), [StopAction::Shutdown]);
        rig.notified("停電期間失去 UPS 連線：正在關機").await;
    }

    /// I4: after the action ran, a cancel is refused and not reported as done.
    #[tokio::test]
    async fn cancelling_after_the_action_is_refused() {
        let rig = Rig::new("late", 1, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.notified("正在關機").await;
        rig.until("done", |s| s.countdown.is_none()).await;
        assert_eq!(rig.stops().len(), 1);
        for _ in 0..2 {
            assert!(rig.send(nlm_ipc::Request::CancelShutdown).await.is_err());
        }
        assert!(rig.power.aborted.load(Ordering::SeqCst), "still tried");
        assert!(rig.h.status().cancelled);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!rig.h.status().events.iter().any(|e| e.text.contains("取消了")));
    }

    /// S1: nobody took the request (no countdown thread): an error, and the countdown stays.
    #[tokio::test]
    async fn shutdown_now_without_the_countdown_thread_is_an_error() {
        let h = UpsHandle::new(
            broadcast::channel(16).0,
            Box::new(FakePower::default()),
            Timing::default(),
        );
        let cfg = UpsConfig {
            enabled: true,
            host: "nas".into(),
            shutdown: nlm_core::ups::ShutdownPolicy {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        h.configure(&cfg);
        let low = UpsData {
            status: "OB LB".into(),
            ..Default::default()
        };
        h.reading(&target_of(&cfg), &low, false, &values(&low));
        assert!(h.shutdown_now().await.is_err());
        assert!(h.status().countdown.unwrap().remaining_secs > 30);
        assert!(h.cancel_shutdown().is_ok());
    }

    fn poller(timing: Timing) -> Poller {
        Poller {
            h: UpsHandle::new(broadcast::channel(16).0, Box::new(FakePower::default()), timing),
            timing,
            client: None,
            failures: 0,
            off: false,
            last: None,
        }
    }

    /// I5: with the longest interval that can be set, the next poll on battery comes within
    /// five seconds; on mains nothing changes.
    #[tokio::test]
    async fn on_battery_the_ups_is_read_often() {
        let nut = Arc::new(Mutex::new(("OL".to_string(), 100.0)));
        let port = fake_nut(nut.clone()).await;
        let mut p = poller(Timing::default());
        let cfg = UpsConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port,
            poll_secs: 60,
            shutdown: nlm_core::ups::ShutdownPolicy {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        p.h.publish(&cfg, Ok(String::new()));
        for (st, secs) in [
            ("OL", 60),
            ("OB DISCHRG", 5),
            ("WAIT", 5),
            ("DOWN", 5),
            ("OB DISCHRG", 5),
            ("OL CHRG", 60),
            ("DOWN", 60),
            ("OL", 60),
        ] {
            *nut.lock().unwrap() = (st.into(), 90.0);
            assert_eq!(p.round().await, Duration::from_secs(secs), "{st}");
        }
        assert!(p.h.status().countdown.is_none());
    }

    /// The same while the UPS answers without telling about the power, and no scheduled self-test
    /// starts.
    #[tokio::test]
    async fn after_the_battery_a_state_without_power_is_read_often() {
        let nut = Arc::new(Mutex::new(("OL".to_string(), 100.0)));
        let port = fake_nut(nut.clone()).await;
        let mut p = poller(Timing::default());
        let cfg = UpsConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port,
            poll_secs: 60,
            ..Default::default()
        };
        p.h.publish(&cfg, Ok(String::new()));
        for (st, last, secs) in [
            ("BYPASS", None, 60),
            ("OL", Some("狀態 OL"), 60),
            ("BYPASS", Some("狀態 OL"), 60),
            ("OB DISCHRG", Some("狀態 OB DISCHRG"), 5),
            ("BYPASS", Some("狀態 OB DISCHRG"), 5),
            ("FSD OFF LB", Some("狀態 OB DISCHRG"), 5),
            ("OL BYPASS", Some("狀態 OL BYPASS"), 60),
        ] {
            *nut.lock().unwrap() = (st.into(), 90.0);
            assert_eq!(p.round().await, Duration::from_secs(secs), "{st}");
            assert_eq!(p.h.may_test(), secs == 60, "{st}");
            let said = p.h.core.engine().last_state.as_deref().map(describe);
            let said = said.as_deref().and_then(|d| d.split('，').next());
            assert_eq!(said, last, "after {st}");
        }
    }

    /// I5: so an FSD without UPS state is seen while the reading on battery is fresh.
    #[tokio::test]
    async fn a_long_interval_does_not_hide_a_forced_shutdown() {
        let rig = Rig::new("long-poll", 1, Duration::from_secs(3)).await;
        rig.set(|c| {
            c.poll_secs = 60;
            c.shutdown.on_link_loss = false;
        })
        .await;
        rig.ups("OB DISCHRG", 90.0);
        rig.h.nudge();
        rig.until("on battery", |s| s.values.as_ref().is_some_and(|v| v.on_battery()))
            .await;
        rig.ups("FSD WAIT", 90.0);
        let st = rig.until("countdown", |s| s.countdown.is_some()).await;
        assert_eq!(st.countdown.unwrap().reason, CountdownReason::LowBattery);
    }

    /// Reading more often stores little more: the sampler decides by what changed.
    #[test]
    fn reading_often_on_battery_stores_few_samples() {
        let stored = |every: usize| {
            let mut s = HistorySampler::default();
            let mut n = 0;
            for t in (0..1800).step_by(every) {
                let d = UpsData {
                    status: "OB DISCHRG".into(),
                    battery_charge: Some((100.0 - t as f64 / 30.0).floor()),
                    ups_load: Some(20.0 + (t % 3) as f64),
                    input_voltage: Some(0.0),
                    ..Default::default()
                };
                if s.should_store(t as f64, &d) {
                    s.stored(t as f64, &d);
                    n += 1;
                }
            }
            n
        };
        let (often, seldom) = (stored(5), stored(60));
        assert!(often <= 25 && seldom >= 10, "{often} {seldom}");
    }

    /// S10: like the tracker's last reading, the one for the notifications is about the UPS
    /// that is watched. A late answer from the one before does not bring it back.
    #[tokio::test]
    async fn the_last_state_is_about_the_watched_ups() {
        let base = UpsConfig {
            enabled: true,
            host: "nas".into(),
            ups_name: "ups".into(),
            ..Default::default()
        };
        let other = |f: fn(&mut UpsConfig)| {
            let mut c = base.clone();
            f(&mut c);
            c
        };
        let mut p = poller(Timing::default());
        let last = |p: &Poller| p.h.core.engine().last_state.as_deref().map(describe);
        let read = |p: &mut Poller, st: &str| {
            let s = Settings {
                cfg: base.clone(),
                password: String::new(),
            };
            let d = UpsData {
                status: st.into(),
                ..Default::default()
            };
            p.read(Arc::new(s), &target_of(&base), d);
        };
        for c in [
            other(|c| c.host = "nas2".into()),
            other(|c| c.ups_name = "ups2".into()),
            other(|c| c.enabled = false),
        ] {
            p.h.configure(&base);
            read(&mut p, "OB");
            read(&mut p, "WAIT");
            p.h.configure(&other(|c| c.poll_secs = 30));
            assert_eq!(last(&p).as_deref(), Some("狀態 OB"));
            p.h.configure(&c);
            assert_eq!(last(&p), None);
            read(&mut p, "OB");
            assert_eq!(last(&p), None, "a late answer");
        }
    }

    /// S6: nobody took the request, and meanwhile the power came back: an error again, but
    /// there is no countdown that goes on.
    #[tokio::test]
    async fn shutdown_now_overtaken_by_the_recovery() {
        let h = UpsHandle::new(
            broadcast::channel(16).0,
            Box::new(FakePower::default()),
            Timing::default(),
        );
        let cfg = UpsConfig {
            enabled: true,
            host: "nas".into(),
            shutdown: nlm_core::ups::ShutdownPolicy {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        h.configure(&cfg);
        let reading = |status: &str| {
            let d = UpsData {
                status: status.into(),
                ..Default::default()
            };
            h.reading(&target_of(&cfg), &d, false, &values(&d));
        };
        reading("OB LB");
        let (r, ()) = tokio::join!(h.shutdown_now(), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            reading("OL");
        });
        let e = r.unwrap_err();
        assert!(!e.contains("goes on") && e.contains("over"), "{e}");
        assert!(h.status().countdown.is_none());
    }

    /// S1: without the thread the user is told.
    #[tokio::test]
    async fn a_missing_countdown_thread_is_reported() {
        let rig = Rig::new("no-thread", 1, MINUTE).await;
        no_shutdown(&rig.h.core, "倒數", "no memory");
        rig.notified("UPS 自動關機無法運作").await;
    }

    /// The PC did not sleep while this test runs; the reading is steady.
    #[test]
    fn the_sleep_clock_is_steady() {
        let first = asleep();
        assert_eq!(first.is_some(), cfg!(windows));
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(10));
            if let (Some(a), Some(b)) = (first, asleep()) {
                assert!(a.abs_diff(b) < Duration::from_millis(500), "{a:?} {b:?}");
            }
        }
    }

    /// S1: a panic while the action runs is a failed action; the thread goes on.
    #[tokio::test]
    async fn the_countdown_thread_survives_a_panic() {
        let rig = Rig::new("panic", 1, MINUTE).await;
        rig.power.panics.store(true, Ordering::SeqCst);
        rig.ups("OB DISCHRG", 40.0);
        rig.notified("UPS 自動關機失敗").await;
        rig.until("not stuck at zero", |s| s.countdown.is_none()).await;
        rig.power.panics.store(false, Ordering::SeqCst);
        // Another outage: counted down and run.
        rig.ups("OL", 100.0);
        rig.until("on mains", |s| s.values.as_ref().is_some_and(|v| !v.on_battery()))
            .await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("ran again", |_| rig.stops().len() == 2).await;
    }

    /// S5: the clean-up after a panic panics, too: the thread still goes on, and the failure is
    /// reported.
    #[tokio::test]
    async fn the_countdown_thread_survives_a_panic_while_recovering() {
        let rig = Rig::new("panic2", 1, MINUTE).await;
        rig.power.panics.store(true, Ordering::SeqCst);
        rig.h.core.faults.recovery.set();
        rig.ups("OB DISCHRG", 40.0);
        rig.until("ran", |_| !rig.stops().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(rig.h.status().countdown.is_none(), "stuck at zero");
        rig.notified("UPS 自動關機失敗").await;
        assert_eq!(rig.stops().len(), 1);
    }

    /// S5: a thread that ends while the service runs is reported, one that ends with it not.
    #[test]
    fn a_thread_that_ends_is_reported() {
        let h = UpsHandle::new(
            broadcast::channel(16).0,
            Box::new(FakePower::default()),
            Timing::default(),
        );
        let (tx, rx) = watch::channel(false);
        let end = || {
            drop(Watchdog {
                core: &h.core,
                stop: &rx,
                what: "倒數",
            });
            h.core.queue.next(Duration::ZERO)
        };
        let Some(Record::Effect(e)) = end() else {
            panic!("nothing reported")
        };
        assert_eq!((e.severity, e.key), (Severity::Critical, "countdown-thread"));
        tx.send(true).unwrap();
        assert!(end().is_none());
    }

    /// I5: what a full queue leaves out, and what it keeps.
    #[test]
    fn a_full_queue_keeps_the_changes() {
        let q = Queue::new(4);
        let push = |sample, at| q.push(sample, Record::ResetCalibration { at });
        let rest = || {
            let mut v = Vec::new();
            while let Some(Record::ResetCalibration { at }) = q.next(Duration::ZERO) {
                v.push(at);
            }
            v
        };
        push(false, 1);
        push(true, 2);
        push(true, 3);
        push(false, 4);
        // Full: a new sample goes; a change takes the place of the oldest sample.
        push(true, 5);
        push(false, 6);
        push(false, 7);
        assert_eq!(q.gaps(), (3, 0));
        // Only changes left: the queue grows instead.
        push(false, 8);
        push(true, 9);
        assert_eq!(rest(), [1, 4, 6, 7, 8]);
        assert_eq!(q.gaps(), (1, 0));
        // Up to a limit; then the oldest go, and that is known.
        let hard = (4 * QUEUE_HARD) as i64;
        (0..hard + 3).for_each(|i| push(false, i));
        let v = rest();
        assert_eq!((v.len() as i64, v[0], v[v.len() - 1]), (hard, 3, hard + 2));
        assert_eq!(q.gaps(), (0, 3));
    }

    /// I5: records lost to a database that hung for very long are mentioned in the event list.
    #[tokio::test]
    async fn lost_records_are_reported() {
        let rig = Rig::new("overflow", 30, MINUTE).await;
        {
            let _held = freeze(&rig.app, Duration::from_secs(20));
            for at in 0..32 * QUEUE_HARD as i64 + 20 {
                let target = "test".into();
                rig.h.core.queue.push(false, Record::Connected { at, target });
            }
            assert_eq!(rig.h.core.queue.lock().list.len(), 32 * QUEUE_HARD);
        }
        rig.until("reported", |s| s.events.iter().any(|e| e.text.contains("未儲存")))
            .await;
    }

    /// I5: the poller uses a cached password; a change reaches it, and the old one never goes
    /// to another server.
    #[tokio::test]
    async fn a_password_change_reaches_the_poller() {
        let rig = Rig::new("password", 30, MINUTE).await;
        let set = |p: &'static str| {
            let r = nlm_ipc::Request::SetUpsPassword(Some(p.into()));
            async {
                let r = rig.app.handle(r, true).await;
                assert!(matches!(r, nlm_ipc::Response::Ok), "{r:?}");
            }
        };
        rig.set(|c| c.username = "monitor".into()).await;
        for p in ["first-one", "second-one"] {
            set(p).await;
            rig.until(p, |s| rig.heard(p) && s.password_set && s.link == UpsLink::Connected)
                .await;
        }
        // Bound to this server from here on.
        rig.set(|c| c.poll_secs = 2).await;
        let other = Said::default();
        let port = fake_nut_with(rig.nut.clone(), Default::default(), other.clone()).await;
        rig.set(|c| c.port = port).await;
        let target = format!(":{port}");
        rig.until("the other server", |s| {
            s.target.ends_with(&target) && s.link == UpsLink::Connected
        })
        .await;
        let said = other.lock().unwrap().clone();
        assert!(said.iter().any(|l| l.contains("monitor")), "{said:?}");
        assert!(!said.iter().any(|l| l.contains("PASSWORD")), "{said:?}");
        assert!(!rig.h.status().password_set);
    }

    /// I5: a panic in the poller or in the recorder ends neither of them.
    #[tokio::test]
    async fn poller_and_recorder_survive_a_panic() {
        let rig = Rig::new("panic3", 30, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        rig.h.core.faults.poll.set();
        rig.until("noticed", |s| matches!(s.link, UpsLink::Failed(_))).await;
        rig.h.core.faults.record.set();
        // This change is read, and its record is the one that panics.
        rig.ups("OL CHRG", 45.0);
        rig.until("cancelled", |s| s.countdown.is_none()).await;
        rig.notified("電力恢復，已取消自動關機").await;
        rig.ups("OL", 100.0);
        rig.until("recorded again", |s| s.events.iter().any(|e| e.text.contains("→ OL）")))
            .await;
        assert!(rig.stops().is_empty());
    }

    /// FSD the server never cleared, found when monitoring starts on mains: nothing, also after
    /// the server was away. A new one counts down.
    #[tokio::test]
    async fn an_old_forced_shutdown_does_not_count_down() {
        let rig = Rig::new("old-fsd", 30, MINUTE).await;
        rig.set(|c| (c.enabled, c.shutdown.trust_fsd) = (false, true)).await;
        rig.until("off", |s| s.link == UpsLink::Off).await;
        rig.ups("OL FSD", 100.0);
        rig.set(|c| c.enabled = true).await;
        let has = |st: &UpsStatus, f: &str| st.values.as_ref().is_some_and(|v| v.flag(f));
        rig.until("read", |s| has(s, "FSD")).await;
        rig.ups("DOWN", 0.0);
        rig.until("failed", |s| matches!(s.link, UpsLink::Failed(_))).await;
        rig.ups("OL FSD", 100.0);
        rig.until("back", |s| s.link == UpsLink::Connected).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(rig.h.status().countdown, None);
        rig.ups("OL", 100.0);
        rig.until("cleared", |s| !has(s, "FSD")).await;
        rig.ups("OL FSD", 100.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        assert!(rig.stops().is_empty());
    }

    /// A scheduled self-test must not go out while a shutdown is being decided, on mains
    /// either (the server forces a shutdown). The user's own commands do.
    #[tokio::test]
    async fn only_scheduled_tests_wait_for_the_countdown() {
        let rig = Rig::new("no-test", 30, MINUTE).await;
        rig.set(|c| c.shutdown.trust_fsd = true).await;
        rig.ups("OL FSD", 100.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        let local = now() + crate::forward::utc_offset();
        rig.set(|c| {
            c.self_test.enabled = true;
            c.self_test.at_minute = (local.rem_euclid(86_400) / 60) as _;
        })
        .await;
        let run = nlm_ipc::Request::UpsRun("beeper.mute".into());
        let r = rig.app.handle(run, true).await;
        assert!(!matches!(r, nlm_ipc::Response::Error { .. }), "{r:?}");
        assert!(rig.heard("INSTCMD ups beeper.mute"));
        // Also when the countdown starts just before a scheduled one goes out.
        let late = send_command(&rig.app, Some("test.battery.start.quick"), Some(&rig.h)).await;
        assert!(late.unwrap_err().contains("not during a shutdown countdown"));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(rig.h.status().countdown.is_some());
        assert!(!rig.heard("INSTCMD ups test."));
        // Over: the scheduled one is made up for.
        rig.ups("OL", 100.0);
        rig.until("sent", |_| rig.heard("INSTCMD ups test.battery.start.quick"))
            .await;
        rig.until("noted", |s| {
            s.self_test.running_since.is_some() && s.events.iter().any(|e| e.text.contains("已開始電池測試"))
        })
        .await;
    }

    impl Rig {
        /// The same answers from another address: for the service another UPS.
        async fn another_server(&self) {
            let port = fake_nut_with(self.nut.clone(), Default::default(), self.said.clone()).await;
            self.set(|c| c.port = port).await;
            let target = format!(":{port}");
            self.until("the other server", |s| {
                s.target.ends_with(&target) && s.link == UpsLink::Connected
            })
            .await;
        }

        /// Turns the scheduled self-test on, due this minute.
        async fn test_due_now(&self) {
            let local = now() + crate::forward::utc_offset();
            self.set(|c| {
                c.self_test.enabled = true;
                c.self_test.at_minute = (local.rem_euclid(86_400) / 60) as _;
            })
            .await;
        }

        async fn charge_read(&self, charge: Option<f64>) {
            let read = |s: &UpsStatus| s.values.as_ref().is_some_and(|v| v.battery_charge == charge);
            self.until("charge", read).await;
        }

        async fn titles(&self) -> Vec<String> {
            let r = self.app.handle(nlm_ipc::Request::List(Default::default()), false).await;
            let nlm_ipc::Response::Notifications(list) = r else {
                panic!("{r:?}")
            };
            list.into_iter().map(|n| n.title).collect()
        }
    }

    /// After an outage the battery is low: a due scheduled test waits until it is at 90%,
    /// without a notification or an event, and is not counted as run meanwhile.
    #[tokio::test]
    async fn a_scheduled_test_waits_for_the_charge() {
        let rig = Rig::new("test-charge", 30, MINUTE).await;
        rig.ups("OL CHRG", 89.0);
        rig.charge_read(Some(89.0)).await;
        rig.test_due_now().await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!rig.heard("INSTCMD ups test."));
        assert_eq!(rig.app.secret(STATE_SELF_TEST_RUN), None);
        assert!(!rig.titles().await.iter().any(|t| t.contains("自我測試")));
        assert!(!rig.h.status().events.iter().any(|e| e.text.contains("自我測試")));
        rig.ups("OL CHRG", 90.0);
        rig.until("sent", |_| rig.heard("INSTCMD ups test.battery.start.quick"))
            .await;
        rig.until("stored", |_| rig.app.secret(STATE_SELF_TEST_RUN).is_some())
            .await;
    }

    /// Held back, and then a reading has no charge (the driver restarts): still not sent.
    #[tokio::test]
    async fn a_held_test_is_not_sent_when_the_charge_is_missing() {
        let rig = Rig::new("test-held", 30, MINUTE).await;
        rig.ups("OL CHRG", 50.0);
        rig.charge_read(Some(50.0)).await;
        rig.test_due_now().await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!rig.heard("INSTCMD ups test."));
        rig.ups("OL", f64::NAN);
        rig.charge_read(None).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!rig.heard("INSTCMD ups test."));
        rig.ups("OL CHRG", 95.0);
        rig.until("sent", |_| rig.heard("INSTCMD ups test.battery.start.quick"))
            .await;
    }

    /// Turned off while a test is held back: nothing is owed, and nothing is noted when it
    /// is turned on again after the make-up time.
    #[tokio::test]
    async fn turning_the_schedule_off_drops_the_held_test() {
        let rig = Rig::new("test-off", 30, MINUTE).await;
        let mut rec = Recorder::new(rig.app.clone(), rig.h.clone());
        let mut cfg = rig.app.config().await.ups;
        cfg.self_test = nlm_core::ups::SelfTestSchedule {
            enabled: true,
            every_days: 1,
            at_minute: 3 * 60,
            deep: false,
        };
        let (slot, off) = (1_795_305_600 + 19 * 3600, 8 * 3600);
        let grace = nlm_core::ups::SELF_TEST_GRACE_SECS;
        assert!(!rec.scheduled(&cfg.self_test, slot + 60, off, Some(55.0), true));
        let mut stopped = cfg.clone();
        stopped.self_test.enabled = false;
        let v = rig.h.status().values.unwrap();
        let test = Testing {
            started: 0,
            running: false,
        };
        rec.self_tests(slot + 120, "ups", &stopped, &v, test).await;
        assert!(!rec.scheduled(&cfg.self_test, slot + grace + 60, off, Some(55.0), true));
        assert!(!rig.h.status().events.iter().any(|e| e.text.contains("未執行")));
    }

    /// A UPS that never reported a charge: the scheduled test runs as it always did.
    #[tokio::test]
    async fn a_scheduled_test_runs_without_a_charge_figure() {
        let rig = Rig::new("test-no-charge", 30, MINUTE).await;
        // The one the rig starts with did: another one.
        rig.ups("OL", f64::NAN);
        rig.another_server().await;
        rig.charge_read(None).await;
        rig.test_due_now().await;
        rig.until("sent", |_| rig.heard("INSTCMD ups test.battery.start.quick"))
            .await;
    }

    /// Poller and recorder without their threads and without a server: readings are recorded
    /// one by one, and the time is the test's.
    struct Bench {
        app: Arc<App>,
        p: Poller,
        rec: Recorder,
        cfg: UpsConfig,
        status: &'static str,
        serial: &'static str,
        dir: std::path::PathBuf,
    }

    /// 03:00 at UTC+8, the time of [`daily`].
    const SLOT: i64 = 1_795_305_600 + 19 * 3600;
    const UTC8: i64 = 8 * 3600;

    fn daily() -> SelfTestSchedule {
        SelfTestSchedule {
            enabled: true,
            every_days: 1,
            at_minute: 3 * 60,
            deep: false,
        }
    }

    impl Bench {
        async fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nlm-ups-{name}-{}-{}", std::process::id(), now()));
            std::fs::create_dir_all(&dir).unwrap();
            let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
            let app = App::open(&dir, &key).await.unwrap();
            let p = poller(Timing::default());
            let rec = Recorder::new(app.clone(), p.h.clone());
            let mut b = Self {
                app,
                p,
                rec,
                cfg: UpsConfig {
                    enabled: true,
                    host: "nas".into(),
                    ups_name: "ups".into(),
                    self_test: daily(),
                    ..Default::default()
                },
                status: "OL",
                serial: "",
                dir,
            };
            b.restart();
            b
        }

        /// The service starts again with the same database.
        fn restart(&mut self) {
            self.p = poller(Timing::default());
            self.rec = Recorder::new(self.app.clone(), self.p.h.clone());
            self.rec.load();
            self.configure(|_| ());
        }

        fn configure(&mut self, f: impl FnOnce(&mut UpsConfig)) {
            f(&mut self.cfg);
            self.p.h.publish(&self.cfg, Ok(String::new()));
        }

        /// The poller reads this; it is not recorded yet.
        fn poll(&mut self, charge: Option<f64>) {
            let mut d = UpsData {
                status: self.status.into(),
                battery_charge: charge,
                ..Default::default()
            };
            d.all_vars.insert("ups.model".into(), "X1".into());
            if !self.serial.is_empty() {
                d.all_vars.insert("ups.serial".into(), self.serial.into());
            }
            let s = Settings {
                cfg: self.cfg.clone(),
                password: String::new(),
            };
            self.p.read(Arc::new(s), &target_of(&self.cfg), d);
        }

        async fn record(&mut self) {
            while let Some(r) = self.p.h.core.queue.next(Duration::ZERO) {
                self.rec.record(r).await;
            }
        }

        /// Read and recorded. The recorder leaves the scheduled test alone, as while one
        /// runs: it is decided in [`Self::due`] only.
        async fn read(&mut self, charge: Option<f64>) {
            self.poll(charge);
            self.rec.sched_pending = Some((now(), false));
            self.record().await;
            self.rec.sched_pending = None;
        }

        /// Whether the test of the watched UPS starts `after` seconds past its time.
        fn due(&mut self, after: i64) -> bool {
            self.rec.test_due(&target_of(&self.cfg), &daily(), SLOT + after, UTC8)
        }

        fn stored(&self) -> Option<String> {
            let v = self.app.secret(STATE_CHARGE)?;
            Some(String::from_utf8(v).unwrap())
        }

        fn unwritable(&self, yes: bool) {
            self.p.h.core.faults.charge_unwritable.store(yes, Ordering::SeqCst);
        }

        /// The record cannot be read from here on, or it can again.
        fn unreadable(&self, yes: bool) {
            let name = yes.then_some(STATE_CHARGE.as_bytes());
            self.app.set_secret(crate::app::TEST_UNREADABLE, name).unwrap();
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The UPS reported a charge, the service starts again and the first reading has none: the
    /// due test waits for a charge of 90%.
    #[tokio::test]
    async fn after_a_restart_a_missing_charge_is_waited_for() {
        let mut b = Bench::new("charge-restart").await;
        b.read(Some(40.0)).await;
        assert!(!b.due(60), "low");
        assert_eq!(b.stored().as_deref(), Some("ups@nas:3493"));
        b.restart();
        b.read(None).await;
        assert!(!b.due(120), "no figure");
        b.read(Some(89.0)).await;
        assert!(!b.due(180));
        b.read(None).await;
        assert!(!b.due(3600));
        b.read(Some(90.0)).await;
        assert!(b.due(3660));
    }

    /// The same until the make-up time is over: one event with a reason that covers it, no
    /// notification, and the next scheduled time counts again.
    #[tokio::test]
    async fn a_charge_missing_all_the_time_is_noted_once() {
        let mut b = Bench::new("charge-gave-up").await;
        b.read(Some(40.0)).await;
        b.restart();
        b.read(None).await;
        let grace = nlm_core::ups::SELF_TEST_GRACE_SECS;
        let noted = |b: &Bench| {
            let all = b.p.h.status().events.into_iter();
            all.filter(|e| e.text.contains("未執行")).collect::<Vec<_>>()
        };
        for after in [60, 3600, grace - 1] {
            assert!(!b.due(after), "{after}");
        }
        assert!(noted(&b).is_empty());
        for after in [grace, grace + 1, grace + 3600] {
            assert!(!b.due(after), "{after}");
        }
        let events = noted(&b);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].ts, SLOT + grace);
        assert!(events[0].text.contains("未回報電量"), "{events:?}");
        assert_eq!(b.app.secret(STATE_SELF_TEST_RUN), None, "not counted as run");
        let r = b.app.handle(nlm_ipc::Request::List(Default::default()), false).await;
        assert!(
            matches!(&r, nlm_ipc::Response::Notifications(l) if l.is_empty()),
            "{r:?}"
        );
        assert!(!b.due(86_400 + 60), "still no figure at the next time");
        b.read(Some(100.0)).await;
        assert!(b.due(86_400 + 120));
    }

    /// It never reported a usable charge, also not before a restart: tested as always.
    #[tokio::test]
    async fn a_ups_that_never_reported_a_charge_is_tested() {
        let mut b = Bench::new("charge-never").await;
        for none in [None, Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
            b.read(none).await;
            assert!(b.due(60), "{none:?}");
        }
        assert_eq!(b.stored(), None);
        b.restart();
        b.read(None).await;
        assert!(b.due(60));
        // 0 and less are figures.
        for charge in [0.0, -1.0] {
            b.app.set_secret(STATE_CHARGE, None).unwrap();
            b.restart();
            b.read(Some(charge)).await;
            assert!(b.stored().is_some(), "{charge}");
            b.read(None).await;
            assert!(!b.due(60), "{charge}");
        }
    }

    /// Another address or name is another UPS: tested until it reports a charge itself. A test
    /// held back for the one before is not held for it.
    #[tokio::test]
    async fn the_charge_record_is_about_one_address() {
        let changes: [fn(&mut UpsConfig); 3] = [
            |c| c.host = "nas2".into(),
            |c| c.port = 3494,
            |c| c.ups_name = "ups2".into(),
        ];
        let mut b = Bench::new("charge-address").await;
        for f in changes {
            b.read(Some(40.0)).await;
            assert!(!b.due(60), "held");
            b.configure(f);
            b.read(None).await;
            assert!(b.due(120), "{:?}", b.cfg);
            b.restart();
            b.read(None).await;
            assert!(b.due(120), "{:?}", b.cfg);
            b.read(Some(50.0)).await;
            assert_eq!(b.stored(), Some(target_of(&b.cfg)));
            b.read(None).await;
            assert!(!b.due(180), "{:?}", b.cfg);
        }
    }

    /// Another UPS at the same address (its serial number differs).
    #[tokio::test]
    async fn a_replaced_ups_starts_without_the_charge_record() {
        let mut b = Bench::new("charge-replaced").await;
        b.serial = "OLD1";
        b.read(Some(40.0)).await;
        assert!(!b.due(60), "held");
        b.serial = "NEW2";
        b.read(None).await;
        assert_eq!(b.stored(), None);
        assert!(b.due(120));
        b.restart();
        b.read(None).await;
        assert!(b.due(120));
        b.read(Some(40.0)).await;
        b.read(None).await;
        assert!(!b.due(180));
        // The old record cannot be deleted: it does not count, and goes with a later reading.
        b.serial = "NEW3";
        b.unwritable(true);
        b.read(None).await;
        assert!(b.stored().is_some() && b.due(240));
        b.unwritable(false);
        b.read(None).await;
        assert_eq!(b.stored(), None);
        assert!(b.due(300));
    }

    /// The driver restarts and knows the model only, not the serial number yet: that is no
    /// other UPS. Nothing is cleared, and a due test waits, held back before or not.
    #[tokio::test]
    async fn a_reading_without_ups_state_is_no_replacement() {
        for held in [false, true] {
            let mut b = Bench::new(if held { "charge-wait-held" } else { "charge-wait" }).await;
            b.serial = "OLD1";
            b.read(Some(40.0)).await;
            if held {
                assert!(!b.due(60));
            }
            b.rec.event(now(), "info", "kept");
            let kept = |b: &Bench| b.p.h.status().events.iter().any(|e| e.text == "kept");
            for status in ["WAIT", "", "FSD WAIT", "BYPASS"] {
                (b.status, b.serial) = (status, "");
                b.read(None).await;
                assert!(b.p.h.may_test(), "{status:?}");
                assert!(!b.due(120), "{held} {status:?}");
                assert!(b.stored().is_some() && kept(&b), "{held} {status:?}");
            }
            // The same one again, and then really another.
            (b.status, b.serial) = ("OL", "OLD1");
            b.read(None).await;
            assert!(!b.due(180) && kept(&b));
            (b.status, b.serial) = ("WAIT", "NEW2");
            b.read(None).await;
            assert!(!b.due(240) && kept(&b), "not told yet");
            b.status = "OL";
            b.read(None).await;
            assert!(b.stored().is_none() && !kept(&b));
            assert!(b.due(300));
        }
    }

    /// Written when it changes, not with every reading, also after a restart.
    #[tokio::test]
    async fn the_charge_record_is_written_once() {
        let mut b = Bench::new("charge-writes").await;
        b.read(Some(40.0)).await;
        assert!(b.stored().is_some());
        // Whatever is written from here on replaces this.
        b.app.set_secret(STATE_CHARGE, Some(b"untouched")).unwrap();
        for charge in [Some(41.0), None, Some(f64::NAN), Some(90.0), Some(40.0)] {
            b.read(charge).await;
        }
        assert_eq!(b.stored().as_deref(), Some("untouched"));
        let target = target_of(&b.cfg);
        b.app.set_secret(STATE_CHARGE, Some(target.as_bytes())).unwrap();
        b.restart();
        b.app.set_secret(STATE_CHARGE, Some(b"untouched")).unwrap();
        b.read(Some(42.0)).await;
        assert_eq!(b.stored().as_deref(), Some("untouched"));
    }

    /// The record cannot be read: a reading without a charge waits; one with a charge writes
    /// the record anew.
    #[tokio::test]
    async fn an_unreadable_charge_record_counts_as_reported() {
        let mut b = Bench::new("charge-unreadable").await;
        b.app.set_secret(STATE_CHARGE, Some(b"damaged")).unwrap();
        b.unreadable(true);
        b.restart();
        b.read(None).await;
        assert!(!b.due(60));
        assert_eq!(b.stored().as_deref(), Some("damaged"));
        b.read(Some(95.0)).await;
        assert_eq!(b.stored(), Some(target_of(&b.cfg)));
        assert!(b.due(120));
        // Not text: not readable either.
        b.unreadable(false);
        b.app.set_secret(STATE_CHARGE, Some(&[0xff, 0xfe])).unwrap();
        b.restart();
        b.read(None).await;
        assert!(!b.due(60));
        // Readable again, and there is no record: a UPS that never reported is tested.
        b.unreadable(true);
        b.app.set_secret(STATE_CHARGE, None).unwrap();
        b.restart();
        b.read(None).await;
        assert!(!b.due(60));
        b.unreadable(false);
        b.read(None).await;
        assert!(!b.due(120), "held back once");
        assert!(!b.due(86_400 + 60), "given up");
        assert!(b.due(86_400 + 120));
    }

    /// The record cannot be written: it counts all the same while the service runs, for this
    /// UPS only, and is written once with the next reading that has a charge.
    #[tokio::test]
    async fn an_unwritable_charge_record_is_tried_again() {
        let mut b = Bench::new("charge-unwritable").await;
        b.serial = "OLD1";
        b.unwritable(true);
        for charge in [40.0, 41.0, 42.0] {
            b.read(Some(charge)).await;
        }
        b.read(None).await;
        assert_eq!(b.stored(), None);
        assert!(!b.due(60), "it did report");
        b.unwritable(false);
        b.read(None).await;
        assert_eq!(b.stored(), None, "no figure to note");
        b.read(Some(40.0)).await;
        assert_eq!(b.stored(), Some(target_of(&b.cfg)));
        b.app.set_secret(STATE_CHARGE, Some(b"untouched")).unwrap();
        b.read(Some(41.0)).await;
        assert_eq!(b.stored().as_deref(), Some("untouched"), "once");

        // Another UPS, by its address or by its serial number, has not reported.
        b.unwritable(true);
        b.configure(|c| c.host = "nas2".into());
        b.read(Some(40.0)).await;
        b.read(None).await;
        assert!(!b.due(120));
        b.configure(|c| c.host = "nas3".into());
        b.read(None).await;
        assert!(b.due(180));
        b.read(Some(40.0)).await;
        b.read(None).await;
        assert!(!b.due(240));
        b.serial = "NEW2";
        b.read(None).await;
        assert!(b.due(300));
    }

    /// Neither readable nor writable: it stays unknown, which counts as reported for any UPS.
    #[tokio::test]
    async fn a_charge_record_neither_readable_nor_writable_stays_unknown() {
        let mut b = Bench::new("charge-neither").await;
        b.unreadable(true);
        b.restart();
        b.unwritable(true);
        b.read(Some(40.0)).await;
        assert_eq!(b.rec.charge_of, ChargeOf::Unread);
        b.read(None).await;
        assert!(!b.due(60));
    }

    /// The reading is about one UPS and the live charge, or the settings the command goes out
    /// with, about another: nothing is decided.
    #[tokio::test]
    async fn a_test_is_not_decided_with_the_charge_of_another_ups() {
        let mut b = Bench::new("charge-mixed").await;
        b.read(Some(100.0)).await;
        let old = target_of(&b.cfg);
        let due = |b: &mut Bench, target: &str| b.rec.test_due(target, &daily(), SLOT + 60, UTC8);
        // The settings changed, the poller has not followed yet.
        b.configure(|c| c.host = "nas2".into());
        let new = target_of(&b.cfg);
        assert!(!due(&mut b, &old) && !due(&mut b, &new));
        // It has; a reading of the old one is still in the queue.
        b.read(Some(100.0)).await;
        assert!(!due(&mut b, &old));
        assert!(due(&mut b, &new));
        // Connecting anew: the values are still the ones from before.
        b.p.h.update(|s| s.link = UpsLink::Connecting);
        assert!(!due(&mut b, &new));
    }

    /// The whole way with the clock of this PC: the charge of a reading is noted before the
    /// test is decided, a missing one is waited for, and enough of it starts the test.
    #[tokio::test]
    async fn a_reading_notes_its_charge_before_the_test_is_decided() {
        let day = || (now() + crate::forward::utc_offset()).div_euclid(86_400);
        loop {
            let mut b = Bench::new("charge-order").await;
            let today = day();
            b.configure(|c| {
                let local = now() + crate::forward::utc_offset();
                c.self_test.at_minute = (local.rem_euclid(86_400) / 60) as _;
            });
            // Both are read before the first is recorded: the live state has no charge then.
            b.poll(Some(40.0));
            b.poll(None);
            b.record().await;
            let early = b.app.secret(STATE_SELF_TEST_RUN);
            // The command itself goes nowhere: monitoring is off in the configuration.
            b.poll(Some(95.0));
            b.record().await;
            let started = b.app.secret(STATE_SELF_TEST_RUN);
            // At midnight the test is no longer due: once more.
            if day() == today {
                assert_eq!(early, None);
                assert!(started.is_some());
                break;
            }
        }
    }

    /// The database hangs while a UPS reports its first charge: it is polled on, and the
    /// countdown starts and ends all the same.
    #[tokio::test]
    async fn a_frozen_database_does_not_hold_up_the_first_charge() {
        let rig = Rig::new("charge-frozen", 600, MINUTE).await;
        rig.ups("OL", f64::NAN);
        rig.another_server().await;
        rig.charge_read(None).await;
        let target = rig.h.status().target;
        let stored = || rig.app.secret(STATE_CHARGE);
        assert_ne!(stored().as_deref(), Some(target.as_bytes()));
        {
            let held = freeze(&rig.app, Duration::from_secs(60));
            let limit = Duration::from_secs(20);
            rig.ups("OL", 80.0);
            let charged = || rig.h.status().values.is_some_and(|v| v.battery_charge == Some(80.0));
            assert!(blocking_until(limit, charged), "not read");
            rig.ups("OB DISCHRG", 40.0);
            assert!(
                blocking_until(limit, || rig.h.status().countdown.is_some()),
                "no countdown"
            );
            rig.ups("OL CHRG", 45.0);
            assert!(
                blocking_until(limit, || rig.h.status().countdown.is_none()),
                "still counting"
            );
            // Fails when the database was given back by the time limit: something waited for it.
            assert!(held.send(()).is_ok(), "waited for the database");
        }
        rig.until("noted", |_| stored().as_deref() == Some(target.as_bytes()))
            .await;
        assert!(rig.stops().is_empty());
    }

    /// The charge holds back the scheduled test only: the user's own goes out.
    #[tokio::test]
    async fn a_manual_test_does_not_wait_for_the_charge() {
        let rig = Rig::new("test-manual", 30, MINUTE).await;
        rig.ups("OL CHRG", 40.0);
        rig.charge_read(Some(40.0)).await;
        rig.test_due_now().await;
        let run = nlm_ipc::Request::UpsRun("test.battery.start.deep".into());
        let r = rig.app.handle(run, true).await;
        assert!(!matches!(r, nlm_ipc::Response::Error { .. }), "{r:?}");
        assert!(rig.heard("INSTCMD ups test.battery.start.deep"));
        assert!(!rig.heard("INSTCMD ups test.battery.start.quick"));
    }

    /// Never charged in the make-up time: not run, one event that says why, no notification,
    /// and nothing more until the next scheduled time.
    #[tokio::test]
    async fn a_test_given_up_for_the_charge_is_noted_once() {
        let rig = Rig::new("test-gave-up", 30, MINUTE).await;
        let mut rec = Recorder::new(rig.app.clone(), rig.h.clone());
        let sched = nlm_core::ups::SelfTestSchedule {
            enabled: true,
            every_days: 1,
            at_minute: 3 * 60,
            deep: false,
        };
        let (slot, off) = (1_795_305_600 + 19 * 3600, 8 * 3600);
        let grace = nlm_core::ups::SELF_TEST_GRACE_SECS;
        let noted = || {
            let all = rig.h.status().events;
            all.into_iter()
                .filter(|e| e.text.contains("未執行"))
                .collect::<Vec<_>>()
        };
        for dt in [60, 600, 3600, grace - 1] {
            assert!(!rec.scheduled(&sched, slot + dt, off, Some(55.0), true), "{dt}");
        }
        assert!(noted().is_empty(), "nothing while it may still start");
        for dt in [grace, grace + 1, grace + 2, grace + 3600, 20 * 3600] {
            assert!(!rec.scheduled(&sched, slot + dt, off, Some(55.0), true), "{dt}");
        }
        let events = noted();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].ts, slot + grace);
        assert!(events[0].text.contains("90%") && events[0].text.contains("6 小時"));
        assert_eq!(rig.app.secret(STATE_SELF_TEST_RUN), None, "not counted as run");
        assert!(!rig.titles().await.iter().any(|t| t.contains("自我測試")));
        // The next day's time: charged now, it starts.
        assert!(rec.scheduled(&sched, slot + 86_400 + 60, off, Some(96.0), true));
        assert_eq!(noted().len(), 1);
    }

    /// The service stops while the database is held for `held`: how long the wait takes, whether
    /// it reports success, and whether the last change was stored.
    async fn stop_with_a_busy_database(name: &str, held: Duration) -> (Duration, bool, bool) {
        let rig = Rig::new(name, 30, MINUTE).await;
        let _held = freeze(&rig.app, held);
        rig.ups("OB DISCHRG", 40.0);
        assert!(blocking_until(Duration::from_secs(3), || rig
            .h
            .status()
            .countdown
            .is_some()));
        rig._stop.send(true).unwrap();
        let begun = Instant::now();
        let ok = rig.h.wait_recorded();
        let took = begun.elapsed();
        assert!(ok || rig.h.core.queue.pending() > 0);
        // Again: at once when it is over.
        let again = Instant::now();
        assert!(!ok || (rig.h.wait_recorded() && again.elapsed() < Duration::from_millis(100)));
        let j = rig.app.secret(STATE_EVENTS).unwrap_or_default();
        let stored = String::from_utf8_lossy(&j).contains("秒後關機");
        (took, ok, stored)
    }

    /// I5: what is queued when the service stops is still stored, but not at any price.
    #[tokio::test]
    async fn stopping_stores_what_is_queued() {
        let (took, ok, _) = stop_with_a_busy_database("stop-frozen", Duration::from_secs(9)).await;
        assert!(!ok && (3.4..4.5).contains(&took.as_secs_f64()), "{ok} {took:?}");
        let (took, ok, stored) = stop_with_a_busy_database("stop", Duration::from_secs(2)).await;
        assert!(ok && stored && took < Duration::from_secs(3), "{ok} {stored} {took:?}");
        // The thread is over, but something was not stored: that is no success.
        let rig = Rig::new("stop-late", 30, MINUTE).await;
        rig._stop.send(true).unwrap();
        assert!(rig.h.wait_recorded());
        rig.h.core.queue.push(false, Record::Off);
        assert!(!rig.h.wait_recorded());
        // The recorder never started: nothing to wait for.
        let h = UpsHandle::new(
            broadcast::channel(16).0,
            Box::new(FakePower::default()),
            Timing::default(),
        );
        let begun = Instant::now();
        assert!(h.wait_recorded() && h.wait_recorded());
        assert!(begun.elapsed() < Duration::from_millis(500));
    }

    /// S11: a password that cannot be read is not "no password": the one in use stays, but
    /// never for another server, and it is read again later.
    #[tokio::test]
    async fn an_unreadable_password_keeps_the_old_one() {
        let rig = Rig::new("unreadable", 30, MINUTE).await;
        let r = nlm_ipc::Request::SetUpsPassword(Some("in-use".into()));
        rig.app.handle(r, true).await;
        let used = || rig.h.core.settings().unwrap().password.clone();
        let unreadable = |b: bool| {
            let name = b.then_some(SECRET_PASSWORD.as_bytes());
            rig.app.set_secret(crate::app::TEST_UNREADABLE, name).unwrap();
        };
        unreadable(true);
        rig.app.publish_ups(&rig.h).await;
        assert_eq!(used(), "in-use");
        assert!(commands(&rig.app, None)
            .await
            .unwrap_err()
            .contains("could not be read"));
        // Changed behind the poller's back, so that reading it again shows.
        rig.app.set_secret(SECRET_PASSWORD, Some(b"newer")).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(used(), "in-use");
        unreadable(false);
        rig.until("read again", |_| used() == "newer").await;

        let h = UpsHandle::new(
            broadcast::channel(16).0,
            Box::new(FakePower::default()),
            Timing::default(),
        );
        let mut cfg = rig.app.config().await.ups;
        h.publish(&cfg, Ok("in-use".into()));
        cfg.port ^= 1;
        h.publish(&cfg, Err("unreadable".into()));
        assert_eq!(h.core.settings().unwrap().password, "");
        assert!(h.core.password_unread.load(Ordering::SeqCst));
    }

    /// I7: automatic shutdown can be switched off during a countdown although the password
    /// cannot be read.
    #[tokio::test]
    async fn switching_off_works_with_an_unreadable_password() {
        let rig = Rig::new("off", 30, MINUTE).await;
        let r = nlm_ipc::Request::SetUpsPassword(Some("in-use".into()));
        rig.app.handle(r, true).await;
        rig.set(|_| ()).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        let name = Some(SECRET_PASSWORD.as_bytes());
        rig.app.set_secret(crate::app::TEST_UNREADABLE, name).unwrap();
        rig.set(|c| c.shutdown.enabled = false).await;
        assert!(rig.h.status().countdown.is_none());
        assert_eq!(rig.h.core.settings().unwrap().password, "in-use");
    }

    /// S13: different reasons are different notifications, also within minutes.
    #[tokio::test]
    async fn every_reason_for_the_end_is_notified() {
        let rig = Rig::new("reasons", 30, MINUTE).await;
        rig.ups("OB DISCHRG", 40.0);
        rig.until("countdown", |s| s.countdown.is_some()).await;
        let cancelled = |cause| Change::Cancelled {
            cause,
            reason: Reason::LowBattery,
        };
        let all = [CancelCause::Recovered, CancelCause::Settings, CancelCause::Slept].map(cancelled);
        rig.h.core.report(all.to_vec(), None, None);
        rig.ups("OL", 100.0);
        for text in [
            "在門檻以上，已取消",
            "設定已變更，已取消",
            "已從睡眠恢復",
            "電力恢復，已取消",
        ] {
            rig.notified(text).await;
        }
    }

    #[tokio::test]
    async fn scan_checks_the_prefix() {
        assert!(scan("10.0").await.is_err());
        assert!(scan("300.1.1").await.is_err());
    }
}
