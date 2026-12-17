//! UPS monitoring (M6, ported from WinNUT-Client-RS): polls a NUT server, keeps the history
//! (sampling rules of `nlm_nut::history`, 365 days), turns status changes into notifications,
//! and runs the low-battery countdown and shutdown / hibernate / sleep of this PC (the service
//! runs as LocalSystem). The user can cancel a countdown from the control center or the CLI.

use crate::app::App;
use crate::now;
use log::{info, warn};
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_core::ups::{Countdown, StopAction, UpsConfig, UpsLink, UpsSample, UpsStatus, UpsValues};
use nlm_ipc::Event;
use nlm_nut::client::NutClient;
use nlm_nut::events::{transition, UpsEvent};
use nlm_nut::history::{HistorySampler, RETENTION_DAYS};

/// History older than this is thinned to one sample per [`COMPACT_BUCKET_SECS`] (status
/// changes stay exact); the charts zoom only within this week.
const COMPACT_AFTER_DAYS: i64 = 7;
const COMPACT_BUCKET_SECS: i64 = 1800;
use nlm_nut::models::{NutConfig, UpsData};
use nlm_nut::shutdown::{Decision, ShutdownConfig, ShutdownTracker};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Notify};

pub const SECRET_PASSWORD: &str = "ups.password";
/// The last self-test (kept in the encrypted store's small key-value table).
const STATE_SELF_TEST: &str = "state.ups.selftest";
/// The event list, kept across restarts (JSON of `Vec<UpsLogEntry>`).
const STATE_EVENTS: &str = "state.ups.events";
/// When the last scheduled self-test was started (unix seconds, as text).
const STATE_SELF_TEST_RUN: &str = "state.ups.selftest.run";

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
        id: v.get("id")?.as_str()?.to_string(),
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

fn save_calibration(app: &App, c: &nlm_core::ups::RuntimeCalibration) {
    if let Ok(j) = serde_json::to_vec(c) {
        let _ = app.set_secret(STATE_CALIBRATION, Some(&j));
    }
}

/// `data` for the shutdown check, and the learned runtime: `battery.runtime` becomes the
/// shorter of the UPS's estimate and the one learned from real discharges.
pub fn calibrated(data: &UpsData, c: Option<&nlm_core::ups::RuntimeCalibration>) -> (UpsData, Option<f64>) {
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
    }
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

#[derive(Clone, Default)]
pub struct UpsHandle {
    status: Arc<Mutex<UpsStatus>>,
    nudge: Arc<Notify>,
    cancel: Arc<AtomicBool>,
    reset_calibration: Arc<AtomicBool>,
    /// Unix time a battery test was started from here (0: none).
    test_started: Arc<std::sync::atomic::AtomicI64>,
}

impl UpsHandle {
    /// A test command was sent: the coming OB / OL changes are the test, not an outage.
    pub fn test_started(&self) {
        self.test_started.store(now(), Ordering::SeqCst);
        self.nudge.notify_one();
    }

    pub fn status(&self) -> UpsStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    /// The user cancels the countdown (or a delayed shutdown already started).
    pub fn cancel_shutdown(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        nlm_netcfg::power::abort();
        self.nudge.notify_one();
    }

    /// Forget the learned runtime (picked up at the next poll).
    pub fn reset_calibration(&self) {
        self.reset_calibration.store(true, Ordering::SeqCst);
        self.nudge.notify_one();
    }
}

fn update(app: &App, h: &UpsHandle, f: impl FnOnce(&mut UpsStatus)) {
    let changed = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        (*st != before).then(|| st.clone())
    };
    if let Some(st) = changed {
        let _ = app.event_sender().send(Event::Ups(Box::new(st)));
    }
}

/// Adds an entry to the event list on the UPS page.
fn log_event(app: &App, h: &UpsHandle, level: &str, text: impl Into<String>) {
    let text = text.into();
    update(app, h, |s| s.log(now(), level, text));
    if let Ok(j) = serde_json::to_vec(&h.status().events) {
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

async fn notify(app: &App, target: &str, severity: Severity, title: String, body: String, key: &str) {
    let n = NewNotification {
        source: Source::Nut,
        origin: target.to_string(),
        severity,
        title,
        body,
        tags: vec!["ups".into()],
        raw: None,
        dedupe_key: Some(format!("ups:{target}:{key}")),
        received_at: now(),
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

/// What one configuration needs: (config, password).
type Key = (UpsConfig, String);

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> UpsHandle {
    let h = UpsHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut client: Option<(Key, NutClient)> = None;
        let mut tracker = ShutdownTracker::default();
        let mut sampler = HistorySampler::default();
        let mut last_status: Option<String> = None;
        let mut failures = 0u32;
        let mut lost_reported = false;
        let mut last_prune = 0i64;
        let mut user_cancelled = false;
        let mut stored: nlm_core::ups::UpsSelfTest = app
            .secret(STATE_SELF_TEST)
            .and_then(|v| serde_json::from_slice(&v).ok())
            .unwrap_or_default();
        let mut last_test_value: Option<String> = None;
        // A scheduled test that started and has not reported yet: (when, full test).
        let mut sched_pending: Option<(i64, bool)> = None;
        let events: Vec<nlm_core::ups::UpsLogEntry> = app
            .secret(STATE_EVENTS)
            .and_then(|v| serde_json::from_slice(&v).ok())
            .unwrap_or_default();
        // Nothing stored (older versions, or lost): the last result from the event list or
        // the notification center.
        if stored.last_at.is_none() {
            if let Some(found) = recover_self_test(&app, &events) {
                info!("ups: last self-test recovered from the records: {}", found.last_result);
                if let Ok(j) = serde_json::to_vec(&found) {
                    let _ = app.set_secret(STATE_SELF_TEST, Some(&j));
                }
                stored = found;
            }
        }
        // Runtime learned from real discharges; the first time, from the whole history (the
        // outage of 2026-12-14 is in it).
        let mut calib: Option<nlm_core::ups::RuntimeCalibration> = app
            .secret(STATE_CALIBRATION)
            .and_then(|v| serde_json::from_slice(&v).ok())
            .or_else(|| {
                let all = app
                    .store()
                    .ups_history(now() - RETENTION_DAYS as i64 * 86_400, usize::MAX)
                    .ok()?;
                let c = nlm_core::ups::RuntimeCalibration::from_history(&all)?;
                info!("ups: runtime calibrated from the history ({} discharges)", c.discharges);
                save_calibration(&app, &c);
                Some(c)
            });
        // Look again once the UPS is back on mains (and once at start).
        let mut calib_check = true;
        update(&app, &h, |s| {
            s.power = nlm_netcfg::power::capabilities();
            s.self_test = stored;
            s.events = events;
            s.calibration = calib;
        });
        loop {
            // A reset is kept as "nothing learned before now", whether or not the UPS is on.
            if h.reset_calibration.swap(false, Ordering::SeqCst) {
                let c = nlm_core::ups::RuntimeCalibration::reset_at(now());
                save_calibration(&app, &c);
                calib = Some(c);
                update(&app, &h, |s| s.calibration = calib);
                log_event(&app, &h, "info", "已清除依實際放電學得的剩餘時間");
            }
            let cfg = app.config().await.ups;
            let password = app
                .secret(SECRET_PASSWORD)
                .map(|v| String::from_utf8_lossy(&v).into_owned())
                .unwrap_or_default();
            let target = format!("{}@{}:{}", cfg.ups_name, cfg.host, cfg.port);
            let password_set = !password.is_empty();
            if !cfg.enabled || cfg.issue().is_some() {
                if let Some((_, mut c)) = client.take() {
                    let _ = c.disconnect().await;
                }
                tracker = ShutdownTracker::default();
                last_status = None;
                // Readings go; what was recorded (last self-test, event list) stays.
                update(&app, &h, |s| {
                    *s = UpsStatus {
                        power: s.power,
                        password_set,
                        self_test: nlm_core::ups::UpsSelfTest {
                            running_since: None,
                            ..s.self_test.clone()
                        },
                        events: std::mem::take(&mut s.events),
                        ..Default::default()
                    }
                });
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                    _ = h.nudge.notified() => {}
                    _ = stop.changed() => break,
                }
                continue;
            }
            let key: Key = (cfg.clone(), password.clone());
            if client.as_ref().is_some_and(|(k, _)| *k != key) {
                if let Some((_, mut c)) = client.take() {
                    let _ = c.disconnect().await;
                }
                sampler = HistorySampler::default();
            }
            if client.is_none() {
                update(&app, &h, |s| {
                    s.link = UpsLink::Connecting;
                    s.target = target.clone();
                    s.password_set = password_set;
                });
                let mut c = NutClient::new(NutConfig {
                    host: cfg.host.clone(),
                    port: cfg.port,
                    username: (!cfg.username.is_empty()).then(|| cfg.username.clone()),
                    password: (!password.is_empty()).then(|| password.clone()),
                });
                match c.connect().await {
                    Ok(()) => {
                        log_event(&app, &h, "info", format!("已連線到 {target}"));
                        client = Some((key, c));
                    }
                    Err(e) => info!("ups: connecting to {target}: {e}"),
                }
            }
            let poll = match client.as_mut() {
                Some((_, c)) => match tokio::time::timeout(POLL_TIMEOUT, c.get_ups_data(&cfg.ups_name)).await {
                    Ok(Ok(d)) => Ok(d),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err("timed out".to_string()),
                },
                None => Err(format!("cannot connect to {}:{}", cfg.host, cfg.port)),
            };
            let t = now();
            match poll {
                Ok(data) => {
                    let mut v = values(&data);
                    // The shutdown check uses the shorter of the UPS's and the learned runtime.
                    let (effective, est) = calibrated(&data, calib.as_ref());
                    v.runtime_calibrated = est;
                    if lost_reported {
                        notify(
                            &app,
                            &target,
                            Severity::Info,
                            "UPS 連線已恢復".into(),
                            describe(&v),
                            "link-back",
                        )
                        .await;
                        lost_reported = false;
                        log_event(&app, &h, "info", "UPS 連線已恢復");
                    }
                    failures = 0;
                    // The records (events, last self-test) belong to one UPS: cleared only
                    // when another one answers, never when the connection or settings change.
                    if let Some(id) = v.identity() {
                        match load_identity(&app) {
                            Some(known) if known.id == id => {}
                            Some(known) => {
                                info!("ups: replaced ({} → {id}); records cleared", known.id);
                                let _ = app.set_secret(STATE_SELF_TEST, None);
                                let _ = app.set_secret(STATE_EVENTS, None);
                                save_identity(
                                    &app,
                                    &Identity {
                                        id: id.clone(),
                                        since: t,
                                    },
                                );
                                update(&app, &h, |s| {
                                    s.events.clear();
                                    s.self_test = Default::default();
                                });
                                last_test_value = None;
                                log_event(&app, &h, "info", "偵測到更換 UPS，舊的事件與自我測試紀錄已清除");
                            }
                            // First time: the records so far are this UPS's.
                            None => save_identity(&app, &Identity { id, since: 0 }),
                        }
                    }
                    // Scheduled self-test: on mains only, never during a shutdown countdown or
                    // while another test runs.
                    let sched = cfg.self_test;
                    if sched.enabled
                        && sched_pending.is_none()
                        && !v.on_battery()
                        && h.status().countdown.is_none()
                        && {
                            let started = h.test_started.load(Ordering::SeqCst);
                            started == 0 || t - started >= TEST_WINDOW
                        }
                    {
                        let offset = crate::forward::utc_offset();
                        let last = app
                            .secret(STATE_SELF_TEST_RUN)
                            .and_then(|b| String::from_utf8_lossy(&b).trim().parse::<i64>().ok());
                        if sched.due(last, t, offset) {
                            // Recorded first: a failure is not retried every poll.
                            let _ = app.set_secret(STATE_SELF_TEST_RUN, Some(t.to_string().as_bytes()));
                            info!("ups: scheduled self-test ({})", sched.command());
                            match commands(&app, Some(sched.command())).await {
                                Ok(_) => sched_pending = Some((t, sched.deep)),
                                Err(e) => {
                                    warn!("ups: scheduled self-test could not start: {e}");
                                    notify(
                                        &app,
                                        &target,
                                        Severity::Warning,
                                        "UPS 排程自我測試無法啟動".into(),
                                        format!("指令 {}：{e}", sched.command()),
                                        "selftest-start",
                                    )
                                    .await;
                                    log_event(&app, &h, "warning", format!("排程自我測試無法啟動（{e}）"));
                                }
                            }
                        }
                    }
                    // Started but no result in time: that is a warning too.
                    if let Some((at, deep)) = sched_pending {
                        let limit = if deep { 4 * 3600 } else { 15 * 60 };
                        if t - at > limit {
                            sched_pending = None;
                            notify(
                                &app,
                                &target,
                                Severity::Warning,
                                "UPS 排程自我測試沒有回報結果".into(),
                                format!(
                                    "已於 {} 分鐘前開始，UPS 仍未回報結果（ups.test.result）。",
                                    (t - at) / 60
                                ),
                                "selftest-silent",
                            )
                            .await;
                            log_event(&app, &h, "warning", "排程自我測試沒有回報結果");
                        }
                    }
                    // Self-test: keep the result NUT shows only for a while.
                    let started = h.test_started.load(Ordering::SeqCst);
                    let testing_window = started > 0 && t - started < TEST_WINDOW;
                    let raw = v.var("ups.test.result").unwrap_or("").to_string();
                    let in_progress = raw.to_ascii_lowercase().contains("in progress");
                    if last_test_value.as_deref() != Some(raw.as_str()) {
                        let first = last_test_value.is_none();
                        last_test_value = Some(raw.clone());
                        if nlm_core::ups::final_test_result(&raw) {
                            let known = h.status().self_test;
                            // At start-up, a result already stored is not a new one.
                            if !(first && known.last_result == raw) {
                                let st = nlm_core::ups::UpsSelfTest {
                                    last_result: raw.clone(),
                                    last_at: Some(t),
                                    running_since: None,
                                };
                                if let Ok(j) = serde_json::to_vec(&st) {
                                    let _ = app.set_secret(STATE_SELF_TEST, Some(&j));
                                }
                                let (sev, level, title) = match st.outcome() {
                                    "passed" => (Severity::Info, "info", "UPS 自我測試通過"),
                                    "warning" => (Severity::Warning, "warning", "UPS 自我測試有警告"),
                                    // Anything but "passed" is an alert.
                                    "aborted" => (Severity::Warning, "warning", "UPS 自我測試已中止"),
                                    _ => (Severity::Error, "error", "UPS 自我測試失敗"),
                                };
                                info!("ups: self-test result: {raw}");
                                notify(&app, &target, sev, title.into(), format!("結果：{raw}"), "selftest").await;
                                log_event(&app, &h, level, format!("{title}（{raw}）"));
                                h.test_started.store(0, Ordering::SeqCst);
                                sched_pending = None;
                                update(&app, &h, |s| s.self_test = st);
                            }
                        }
                    }
                    let running = in_progress || testing_window;
                    update(&app, &h, |s| {
                        s.self_test.running_since = if running {
                            s.self_test
                                .running_since
                                .or(Some(if started > 0 { started } else { t }))
                        } else {
                            None
                        };
                    });
                    // Status changes → notifications.
                    if let Some(prev) = &last_status {
                        // Every change goes to the event list, like WinNUT shows it.
                        if prev.trim() != v.status.trim() {
                            let level = nlm_core::ups::status_change_level(prev, &v.status);
                            let text = nlm_core::ups::status_change_text(prev, &v.status, true);
                            log_event(
                                &app,
                                &h,
                                if running && level == "warning" { "info" } else { level },
                                text,
                            );
                        }
                        for ev in transition(prev, &v.status) {
                            // A battery test switches to battery on purpose: an event, no alarm.
                            if running && matches!(ev, UpsEvent::PowerLost | UpsEvent::PowerRestored) {
                                let text = if ev == UpsEvent::PowerLost {
                                    "電池測試：改用電池供電"
                                } else {
                                    "電池測試：回到市電"
                                };
                                log_event(&app, &h, "info", text);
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
                            notify(&app, &target, sev, title.into(), describe(&v), key).await;
                            let level = match sev {
                                Severity::Info | Severity::Notice => "info",
                                Severity::Warning => "warning",
                                _ => "error",
                            };
                            log_event(&app, &h, level, title);
                        }
                    }
                    last_status = Some(v.status.clone());
                    // History.
                    if sampler.should_store(t as f64, &data) {
                        let s = UpsSample {
                            ts: t,
                            status: v.status.clone(),
                            input_voltage: v.input_voltage,
                            output_voltage: v.output_voltage,
                            load: v.load,
                            charge: v.battery_charge,
                        };
                        match app.store().insert_ups_sample(&cfg.ups_name, &s) {
                            Ok(()) => sampler.stored(t as f64, &data),
                            Err(e) => warn!("ups: storing history failed: {e}"),
                        }
                    }
                    if v.on_battery() {
                        calib_check = true;
                    } else if calib_check {
                        calib_check = false;
                        let recent = app
                            .store()
                            .ups_history(t - CALIBRATION_LOOKBACK, usize::MAX)
                            .unwrap_or_default();
                        let mut c = calib.unwrap_or_default();
                        if c.update_from(&recent) {
                            save_calibration(&app, &c);
                            let full = c.estimate(100.0, v.load.unwrap_or(0.0)).unwrap_or(0.0);
                            info!(
                                "ups: runtime calibrated again (k = {:.0}, {} discharges)",
                                c.k, c.discharges
                            );
                            log_event(
                                &app,
                                &h,
                                "info",
                                format!("已依實際放電重新估計剩餘時間：滿電、目前負載約 {:.0} 分鐘", full / 60.0),
                            );
                            calib = Some(c);
                            update(&app, &h, |s| s.calibration = calib);
                        }
                    }
                    if t - last_prune > 86_400 {
                        let _ = app.store().prune_ups_history(t - RETENTION_DAYS as i64 * 86_400);
                        // Past a week the charts show no finer detail than half an hour.
                        match app
                            .store()
                            .compact_ups_history(t - COMPACT_AFTER_DAYS * 86_400, COMPACT_BUCKET_SECS)
                        {
                            Ok(0) => {}
                            Ok(n) => info!("ups: history older than {COMPACT_AFTER_DAYS} days thinned ({n} rows)"),
                            Err(e) => warn!("ups: thinning the history failed: {e}"),
                        }
                        last_prune = t;
                    }
                    // Shutdown countdown.
                    if h.cancel.swap(false, Ordering::SeqCst) && tracker.is_pending() {
                        tracker.abort();
                        user_cancelled = true;
                        info!("ups: shutdown countdown cancelled by the user");
                        log_event(&app, &h, "warning", "使用者取消了自動關機");
                        notify(
                            &app,
                            &target,
                            Severity::Warning,
                            "已取消 UPS 自動關機".into(),
                            "電力恢復前不會再倒數；請自行儲存工作並關機。".into(),
                            "cancel",
                        )
                        .await;
                    }
                    let was_pending = tracker.is_pending();
                    let decision = tracker.evaluate(&policy(&cfg), &effective, cfg.poll_secs as u64);
                    let action = cfg.shutdown.action;
                    let countdown = match decision {
                        Decision::Warn(n) => {
                            if !was_pending {
                                warn!("ups: critical ({}), {} in {n} s", v.status, action_text(action));
                                log_event(&app, &h, "error", format!("電量不足：{n} 秒後{}", action_text(action)));
                                notify(
                                    &app,
                                    &target,
                                    Severity::Critical,
                                    format!("UPS 電量不足：{n} 秒後{}", action_text(action)),
                                    format!(
                                        "{}\n\n可在控制中心的「UPS」頁取消，或執行 nlm-cli ups cancel。",
                                        describe(&v)
                                    ),
                                    "countdown",
                                )
                                .await;
                            }
                            Some(Countdown {
                                action,
                                remaining_secs: n,
                            })
                        }
                        Decision::Execute(a) => {
                            let a = action_of(a);
                            warn!("ups: running {:?}", a);
                            log_event(&app, &h, "error", format!("正在{}", action_text(a)));
                            notify(
                                &app,
                                &target,
                                Severity::Critical,
                                format!("UPS 電量不足：正在{}", action_text(a)),
                                describe(&v),
                                "execute",
                            )
                            .await;
                            if let Err(e) = nlm_netcfg::power::stop(a, "NasLanManager: UPS battery low") {
                                warn!("ups: {e}");
                            }
                            None
                        }
                        Decision::Cancelled => {
                            log_event(&app, &h, "info", "電力恢復，已取消自動關機");
                            notify(
                                &app,
                                &target,
                                Severity::Notice,
                                "電力恢復，已取消自動關機".into(),
                                describe(&v),
                                "restored",
                            )
                            .await;
                            None
                        }
                        Decision::Idle => None,
                    };
                    if !ShutdownTracker::is_critical(&policy(&cfg), &effective) {
                        user_cancelled = false;
                    }
                    let cancelled = user_cancelled;
                    update(&app, &h, |s| {
                        s.link = UpsLink::Connected;
                        s.target = target.clone();
                        s.values = Some(v);
                        s.updated_at = Some(t);
                        s.countdown = countdown;
                        s.cancelled = cancelled;
                        s.password_set = password_set;
                    });
                }
                Err(e) => {
                    failures += 1;
                    if let Some((_, mut c)) = client.take() {
                        let _ = c.disconnect().await;
                    }
                    if failures == LOST_AFTER && !lost_reported {
                        warn!("ups: {target}: {e}");
                        notify(
                            &app,
                            &target,
                            Severity::Warning,
                            "無法連線到 UPS（NUT 伺服器）".into(),
                            e.clone(),
                            "link",
                        )
                        .await;
                        lost_reported = true;
                        log_event(&app, &h, "warning", format!("無法連線：{e}"));
                    }
                    update(&app, &h, |s| {
                        s.link = UpsLink::Failed(e.clone());
                        s.target = target.clone();
                        s.password_set = password_set;
                        s.countdown = None;
                    });
                }
            }
            // Retry slower while the server cannot be reached.
            let wait = if failures > 0 {
                Duration::from_secs((cfg.poll_secs as u64).max(5))
            } else {
                Duration::from_secs(cfg.poll_secs as u64)
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
    });
    handle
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
    let cfg = app.config().await.ups;
    if !cfg.enabled {
        return Err("UPS monitoring is off".into());
    }
    let password = app
        .secret(SECRET_PASSWORD)
        .map(|v| String::from_utf8_lossy(&v).into_owned())
        .unwrap_or_default();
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
                    log_event(app, &u, "info", text);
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
    /// and the learned one (2026-12-14: UPS 40 min, real 30); without one, the UPS's.
    #[test]
    fn shutdown_uses_the_shorter_runtime() {
        let data = UpsData {
            battery_charge: Some(100.0),
            battery_runtime: Some(2400.0),
            ups_load: Some(15.0),
            ..Default::default()
        };
        let c = nlm_core::ups::RuntimeCalibration {
            k: 18.0, // 18 × 100 / 15 = 120 s
            discharges: 1,
            last_at: 1,
        };
        let (d, est) = calibrated(&data, Some(&c));
        assert_eq!(est, Some(120.0));
        assert_eq!(d.battery_runtime, Some(120.0));
        // The UPS's own estimate when it is shorter.
        let generous = nlm_core::ups::RuntimeCalibration { k: 1800.0, ..c };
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

    /// A NUT server answering LIST UPS / LIST VAR from a shared status string.
    async fn fake_nut(status: Arc<Mutex<(String, f64)>>) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (s, _) = l.accept().await.unwrap();
                let status = status.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let answer = if line == "LIST UPS" {
                            "BEGIN LIST UPS\nUPS ups \"test\"\nEND LIST UPS\n".to_string()
                        } else if line.starts_with("LIST VAR ups") {
                            let (st, charge) = status.lock().unwrap().clone();
                            format!(
                                "BEGIN LIST VAR ups\nVAR ups ups.status \"{st}\"\nVAR ups battery.charge \"{charge}\"\nVAR ups battery.runtime \"900\"\nVAR ups input.voltage \"230\"\nVAR ups ups.load \"20\"\nEND LIST VAR ups\n"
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
        h.cancel_shutdown();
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

    #[tokio::test]
    async fn scan_checks_the_prefix() {
        assert!(scan("10.0").await.is_err());
        assert!(scan("300.1.1").await.is_err());
    }
}
