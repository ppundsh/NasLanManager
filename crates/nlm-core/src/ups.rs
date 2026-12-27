//! UPS monitoring through NUT (M6): configuration, the state the service reports, history
//! samples and statistics. The NUT protocol and the decision logic live in `nlm-nut`.

use crate::notification::{sanitize, truncate_chars};
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StopAction {
    #[default]
    Shutdown,
    Hibernate,
    Sleep,
}

/// Low-battery shutdown of this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShutdownPolicy {
    pub enabled: bool,
    /// On battery and the charge below this percentage…
    pub battery_percent: u32,
    /// …or the runtime left below this many seconds.
    pub runtime_secs: u32,
    pub action: StopAction,
    /// Countdown (cancellable) before the action.
    pub delay_secs: u32,
    /// Obey the NUT server's forced shutdown (FSD) even while the UPS is on line power, as
    /// NUT secondaries do. Off (the default; shown as "only on battery" switched on): FSD
    /// counts only on battery, so a hijacked NAS cannot shut this PC down on its own (side
    /// effect: a shutdown the NAS orders on line power, e.g. before maintenance, is ignored).
    pub trust_fsd: bool,
    /// Also start the countdown when the connection to the NUT server is lost for a minute
    /// during a power failure (the NAS that runs it usually shuts down first). Known cost: a
    /// network-only failure during an outage shuts the PC down too.
    pub on_link_loss: bool,
}

impl Default for ShutdownPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            battery_percent: 30,
            runtime_secs: 120,
            action: StopAction::Shutdown,
            delay_secs: 60,
            trust_fsd: false,
            on_link_loss: true,
        }
    }
}

/// A number of [`ShutdownPolicy`] with limits (design §3.7). 0 or a huge value would switch the
/// automatic shutdown off without saying so, shut down as soon as the power fails, or leave no
/// time to cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownNumber {
    BatteryPercent,
    RuntimeSecs,
    DelaySecs,
}

impl ShutdownNumber {
    pub const ALL: [Self; 3] = [Self::BatteryPercent, Self::RuntimeSecs, Self::DelaySecs];

    /// The values that are allowed.
    pub const fn range(self) -> RangeInclusive<u32> {
        match self {
            Self::BatteryPercent => 1..=100,
            Self::RuntimeSecs => 30..=7200,
            Self::DelaySecs => 10..=3600,
        }
    }

    /// Where the policy keeps it.
    pub fn of(self, p: &mut ShutdownPolicy) -> &mut u32 {
        match self {
            Self::BatteryPercent => &mut p.battery_percent,
            Self::RuntimeSecs => &mut p.runtime_secs,
            Self::DelaySecs => &mut p.delay_secs,
        }
    }

    fn issue(self) -> &'static str {
        match self {
            Self::BatteryPercent => "UPS: battery threshold must be 1–100 %",
            Self::RuntimeSecs => "UPS: runtime threshold must be 30–7200 seconds",
            Self::DelaySecs => "UPS: countdown must be 10–3600 seconds",
        }
    }
}

/// A number changed by [`ShutdownPolicy::adjust`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adjusted {
    pub number: ShutdownNumber,
    pub from: u32,
    pub to: u32,
}

impl ShutdownPolicy {
    /// The first number outside its limits, whether or not the automatic shutdown is on.
    pub fn out_of_range(mut self) -> Option<ShutdownNumber> {
        ShutdownNumber::ALL
            .into_iter()
            .find(|n| !n.range().contains(n.of(&mut self)))
    }

    /// Moves every number outside its limits to the nearest one, whether or not the automatic
    /// shutdown is on, and says which: for settings stored before there were limits.
    pub fn adjust(&mut self) -> Vec<Adjusted> {
        let mut out = Vec::new();
        for number in ShutdownNumber::ALL {
            let (min, max) = number.range().into_inner();
            let value = number.of(self);
            let (from, to) = (*value, (*value).clamp(min, max));
            if from != to {
                *value = to;
                out.push(Adjusted { number, from, to });
            }
        }
        out
    }

    /// The numbers matter, and are checked, only while the automatic shutdown is on.
    pub fn issue(&self) -> Option<&'static str> {
        self.enabled.then(|| self.out_of_range())?.map(ShutdownNumber::issue)
    }
}

/// Scheduled UPS self-test: every `every_days` days at `at_minute` (local time). A result
/// other than "passed" is reported as a warning or an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelfTestSchedule {
    pub enabled: bool,
    /// Days between tests (1–90).
    pub every_days: u32,
    /// Time of day, minutes after local midnight.
    pub at_minute: u16,
    /// The full (deep) battery test instead of the quick one: it runs the battery down
    /// further and takes longer.
    pub deep: bool,
}

impl Default for SelfTestSchedule {
    fn default() -> Self {
        Self {
            enabled: false,
            every_days: 14,
            at_minute: 3 * 60,
            deep: false,
        }
    }
}

/// A scheduled test may still start this long after its time (the PC was off or asleep).
pub const SELF_TEST_GRACE_SECS: i64 = 6 * 3600;

impl SelfTestSchedule {
    pub fn issue(&self) -> Option<&'static str> {
        if !self.enabled {
            return None;
        }
        if !(1..=90).contains(&self.every_days) {
            return Some("UPS self-test: every 1 to 90 days");
        }
        if self.at_minute >= 24 * 60 {
            return Some("UPS self-test: the time is HH:MM");
        }
        None
    }

    /// The NUT instant command it runs.
    pub fn command(&self) -> &'static str {
        if self.deep {
            "test.battery.start.deep"
        } else {
            "test.battery.start.quick"
        }
    }

    /// Whether a test is due at `now` (unix seconds; `offset`: seconds east of UTC), given
    /// when the last scheduled one started. The first one waits for the next scheduled
    /// time; a missed time is made up within [`SELF_TEST_GRACE_SECS`].
    pub fn due(&self, last: Option<i64>, now: i64, offset: i64) -> bool {
        if !self.enabled || self.issue().is_some() {
            return false;
        }
        let slot = self.slot(now, offset);
        if now < slot || now - slot >= SELF_TEST_GRACE_SECS {
            return false;
        }
        match last {
            // Enabled during the day: not at once, at the next time.
            None => now - slot < 3600,
            // A day's slack so the time of day does not drift.
            Some(l) => slot - l >= self.every_days as i64 * 86_400 - 3600,
        }
    }

    /// The scheduled time (unix seconds) on the local day of `now`.
    fn slot(&self, now: i64, offset: i64) -> i64 {
        (now + offset).div_euclid(86_400) * 86_400 + self.at_minute as i64 * 60 - offset
    }
}

/// A scheduled test does not start while the UPS reports a charge under this (percent):
/// right after an outage it would run the battery down again and may start a shutdown.
pub const SELF_TEST_MIN_CHARGE: f64 = 90.0;

/// Whether the reading has a charge: any number counts, 0 and less too.
pub fn charge_reported(charge: Option<f64>) -> bool {
    charge.is_some_and(f64::is_finite)
}

/// Whether the charge lets a scheduled test start. No figure, or one that is not a number,
/// is no report and does not hold it back; whether to wait for one, [`SelfTestGate`] decides.
pub fn self_test_charge_ok(charge: Option<f64>) -> bool {
    charge
        .filter(|c| c.is_finite())
        .is_none_or(|c| c >= SELF_TEST_MIN_CHARGE)
}

/// What to do about the scheduled self-test now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfTestStep {
    /// Nothing is due.
    Idle,
    /// Send the command.
    Start,
    /// Due, and held back until the battery is charged.
    Wait,
    /// Held back for the whole make-up time: not run, and said once.
    GaveUp,
}

/// Holds a due scheduled test back while the charge is low ([`SELF_TEST_MIN_CHARGE`]), for
/// [`SELF_TEST_GRACE_SECS`] after its time at most. Once held back, or for a UPS that is
/// known to report its charge, it starts only with a reported charge at the threshold. Asked
/// only while a test may start otherwise (on mains, no countdown, no test running).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelfTestGate {
    /// The scheduled time that is held back, and the schedule it belongs to.
    waiting: Option<(i64, SelfTestSchedule)>,
}

impl SelfTestGate {
    /// `last`, `now`, `offset` as for [`SelfTestSchedule::due`]; `charge` in percent;
    /// `reported`: this UPS reported a charge before ([`charge_reported`]). After `Start` the
    /// caller stores `now` as the last start.
    pub fn step(
        &mut self,
        sched: &SelfTestSchedule,
        last: Option<i64>,
        now: i64,
        offset: i64,
        charge: Option<f64>,
        reported: bool,
    ) -> SelfTestStep {
        if !sched.enabled || sched.issue().is_some() {
            self.waiting = None;
            return SelfTestStep::Idle;
        }
        let held = match self.waiting {
            // Another schedule, or the clock was set back: that one is not owed.
            Some((at, of)) if of != *sched || now < at => false,
            Some((at, _)) if now - at >= SELF_TEST_GRACE_SECS => {
                self.waiting = None;
                return SelfTestStep::GaveUp;
            }
            Some(_) => true,
            None => false,
        };
        // Held back, it stays due for the whole make-up time, the first one as well.
        if !held && !sched.due(last, now, offset) {
            self.waiting = None;
            return SelfTestStep::Idle;
        }
        // A reading without a figure (the driver restarts) says nothing about a battery that
        // may be low: only a UPS that never reports one is tested without.
        let unknown = !charge_reported(charge) && (held || reported);
        if !unknown && self_test_charge_ok(charge) {
            self.waiting = None;
            return SelfTestStep::Start;
        }
        if !held {
            self.waiting = Some((sched.slot(now, offset), *sched));
        }
        SelfTestStep::Wait
    }
}

/// The NUT server and the UPS to watch. The password is in the encrypted store
/// (`ups.password`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpsConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub ups_name: String,
    pub username: String,
    /// Seconds between polls (1–60).
    pub poll_secs: u32,
    pub shutdown: ShutdownPolicy,
    pub self_test: SelfTestSchedule,
}

impl Default for UpsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 3493,
            ups_name: "ups".into(),
            username: String::new(),
            poll_secs: 2,
            shutdown: ShutdownPolicy::default(),
            self_test: SelfTestSchedule::default(),
        }
    }
}

impl UpsConfig {
    pub fn issue(&self) -> Option<&'static str> {
        self.connection_issue()
            .or(self.shutdown.issue())
            .or(self.self_test.issue().filter(|_| self.enabled))
    }

    /// The server, the UPS name and the poll interval; checked while monitoring is on.
    pub fn connection_issue(&self) -> Option<&'static str> {
        if !self.enabled {
            return None;
        }
        if !crate::forward::valid_host(&self.host) {
            Some("UPS: the NUT server is missing or invalid")
        } else if self.port == 0 {
            Some("UPS: port must be 1–65535")
        } else if self.ups_name.is_empty()
            || !self
                .ups_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
        {
            Some("UPS: invalid UPS name")
        } else if !(1..=60).contains(&self.poll_secs) {
            Some("UPS: poll interval must be 1–60 seconds")
        } else {
            None
        }
    }
}

/// Values shown for the UPS (a subset of NUT's variables).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UpsValues {
    pub status: String,
    pub battery_charge: Option<f64>,
    pub battery_runtime: Option<f64>,
    pub battery_voltage: Option<f64>,
    pub input_voltage: Option<f64>,
    pub input_frequency: Option<f64>,
    pub output_voltage: Option<f64>,
    pub load: Option<f64>,
    pub power_watts: Option<f64>,
    pub nominal_watts: Option<f64>,
    pub temperature: Option<f64>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub driver: Option<String>,
    pub battery_type: Option<String>,
    pub beeper: Option<String>,
    #[serde(default)]
    pub output_frequency: Option<f64>,
    #[serde(default)]
    pub output_current: Option<f64>,
    /// Every NUT variable of the UPS (name, value), sorted by name.
    #[serde(default)]
    pub vars: Vec<(String, String)>,
    /// Seconds left by [`RuntimeCalibration`] (None before a discharge was learned).
    #[serde(default)]
    pub runtime_calibrated: Option<f64>,
}

/// One entry of the UPS event list (status changes, connection, countdown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpsLogEntry {
    pub ts: i64,
    /// "info", "warning" or "error".
    pub level: String,
    pub text: String,
}

impl UpsValues {
    /// The runtime to show (seconds): the shorter of the UPS's estimate and the one learned
    /// from real discharges, and whether it is the learned one.
    pub fn runtime(&self) -> Option<(f64, bool)> {
        match (self.battery_runtime, self.runtime_calibrated) {
            (Some(u), Some(c)) if c < u => Some((c, true)),
            (Some(u), _) => Some((u, false)),
            (None, Some(c)) => Some((c, true)),
            (None, None) => None,
        }
    }

    pub fn flag(&self, f: &str) -> bool {
        self.status.split_whitespace().any(|w| w == f)
    }

    /// A raw NUT variable.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .binary_search_by(|(k, _)| k.as_str().cmp(name))
            .ok()
            .map(|i| self.vars[i].1.as_str())
            .filter(|v| !v.is_empty())
    }

    /// Which physical UPS this is: its serial number, or without one its maker and model.
    /// None when the driver reports neither (then a replacement cannot be told).
    pub fn identity(&self) -> Option<String> {
        let useful = |s: &str| {
            let t = s.trim();
            !t.is_empty()
                && !t.eq_ignore_ascii_case("unknown")
                && t.chars().any(|c| c.is_ascii_alphanumeric() && c != '0')
        };
        let pick = |names: &[&str]| {
            names
                .iter()
                .find_map(|n| self.var(n).filter(|v| useful(v)).map(|v| v.trim().to_string()))
        };
        if let Some(serial) = pick(&["ups.serial", "device.serial"]) {
            return Some(format!("serial:{serial}"));
        }
        let model = pick(&["ups.model", "device.model"])?;
        let mfr = pick(&["ups.mfr", "device.mfr"]).unwrap_or_default();
        Some(format!("model:{mfr}|{model}"))
    }

    pub fn on_battery(&self) -> bool {
        self.flag("OB")
    }

    pub fn var_num(&self, name: &str) -> Option<f64> {
        self.var(name)?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
    }

    /// Battery age in years from `battery.date` (a replacement date) or `battery.mfr.date`;
    /// implausible dates (APC's factory default 2001/09/25, the future) are ignored.
    /// `today` is (year, month, day).
    pub fn battery_age(&self, today: (i64, u32, u32)) -> Option<(f64, String)> {
        let days = |(y, m, d): (i64, u32, u32)| y * 372 + m as i64 * 31 + d as i64;
        ["battery.date", "battery.mfr.date"]
            .iter()
            .filter_map(|k| {
                let raw = self.var(k)?;
                let date = parse_nut_date(raw)?;
                (date.0 >= 2005 && days(date) <= days(today)).then(|| (date, raw.to_string()))
            })
            .max_by_key(|(d, _)| days(*d))
            .map(|((y, m, d), raw)| {
                let years =
                    (today.0 - y) as f64 + (today.1 as f64 - m as f64) / 12.0 + (today.2 as f64 - d as f64) / 365.0;
                ((years * 10.0).round() / 10.0, raw)
            })
    }
}

/// "2021/06/30", "2021-06-30" or APC's "06/30/21" → (year, month, day).
pub fn parse_nut_date(raw: &str) -> Option<(i64, u32, u32)> {
    let parts: Vec<&str> = raw.trim().split(['/', '-']).collect();
    if parts.len() != 3 {
        return None;
    }
    let n = |s: &str| s.parse::<i64>().ok();
    let (y, m, d) = if parts[0].len() == 4 {
        (n(parts[0])?, n(parts[1])?, n(parts[2])?)
    } else if parts[2].len() == 2 {
        (2000 + n(parts[2])?, n(parts[0])?, n(parts[1])?)
    } else {
        return None;
    };
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m as u32, d as u32))
}

/// The UPS status word list in plain words (OL, OB, LB, CHRG…).
/// A NUT instant command name: letters, digits, '.', '_' and '-', at most 64 characters.
/// Names from the server are filtered with it before they reach the control center, and the
/// control center and the CLI refuse anything else before building a command line.
pub fn is_command_name(cmd: &str) -> bool {
    !cmd.is_empty()
        && cmd.len() <= 64
        && cmd
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// Instant commands that can cut the power the PC gets (output off, shutdown, simulated
/// failure, calibration, deep test, bypass). The control center marks them red, and a
/// granted session never covers them (they always ask for UAC).
pub fn affects_output(cmd: &str) -> bool {
    let c = cmd.trim();
    (c.starts_with("load.off") || c.starts_with("shutdown.") || c.starts_with("bypass.start")) && c != "shutdown.stop"
        || matches!(
            c,
            "test.failure.start" | "calibrate.start" | "test.battery.start.deep" | "shutdown.reboot"
        )
}

/// A status change for the event list: "市電・充電中 → 市電（OL CHRG → OL）".
pub fn status_change_text(from: &str, to: &str, zh: bool) -> String {
    let words = |s: &str| {
        let w = status_words(s, zh);
        if w.is_empty() {
            if zh {
                "未知".to_string()
            } else {
                "unknown".to_string()
            }
        } else {
            w.join(if zh { "・" } else { ", " })
        }
    };
    format!("{} → {}（{} → {}）", words(from), words(to), from.trim(), to.trim())
}

/// How serious a status change is: "warning" when it goes on battery or gets a fault flag.
pub fn status_change_level(from: &str, to: &str) -> &'static str {
    let has = |s: &str, f: &str| s.split_whitespace().any(|w| w == f);
    let bad = [
        "OB", "LB", "RB", "OVER", "FSD", "OFF", "TRIM", "BOOST", "BYPASS", "ALARM",
    ];
    if ["LB", "FSD", "OVER"].iter().any(|f| has(to, f) && !has(from, f)) {
        "error"
    } else if bad.iter().any(|f| has(to, f) && !has(from, f)) {
        "warning"
    } else {
        "info"
    }
}

pub fn status_words(status: &str, zh: bool) -> Vec<String> {
    status
        .split_whitespace()
        .map(|w| {
            let t = match (w, zh) {
                ("OL", true) => "市電",
                ("OL", false) => "Online",
                ("OB", true) => "電池供電",
                ("OB", false) => "On battery",
                ("LB", true) => "電量低",
                ("LB", false) => "Low battery",
                ("HB", true) => "電量高",
                ("HB", false) => "High battery",
                ("RB", true) => "需更換電池",
                ("RB", false) => "Replace battery",
                ("CHRG", true) => "充電中",
                ("CHRG", false) => "Charging",
                ("DISCHRG", true) => "放電中",
                ("DISCHRG", false) => "Discharging",
                ("BYPASS", true) => "旁路",
                ("BYPASS", false) => "Bypass",
                ("CAL", true) => "校正中",
                ("CAL", false) => "Calibrating",
                ("OFF", true) => "輸出關閉",
                ("OFF", false) => "Output off",
                ("OVER", true) => "過載",
                ("OVER", false) => "Overload",
                ("TRIM", true) => "降壓",
                ("TRIM", false) => "Trimming",
                ("BOOST", true) => "升壓",
                ("BOOST", false) => "Boosting",
                ("FSD", true) => "強制關機",
                ("FSD", false) => "Forced shutdown",
                (other, _) => other,
            };
            t.to_string()
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
pub enum UpsLink {
    #[default]
    Off,
    Connecting,
    Connected,
    /// Why the last poll failed.
    Failed(String),
}

/// Why a shutdown countdown runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CountdownReason {
    /// Low battery or runtime, or a forced shutdown.
    #[default]
    LowBattery,
    /// The connection to the UPS was lost during a power failure.
    LinkLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Countdown {
    pub action: StopAction,
    /// Rounded up.
    pub remaining_secs: u64,
    #[serde(default)]
    pub reason: CountdownReason,
    /// The same remaining time in milliseconds, at the moment the message was made.
    #[serde(default)]
    pub remaining_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PowerCapabilities {
    pub sleep: bool,
    pub hibernate: bool,
    pub modern_standby: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UpsStatus {
    pub link: UpsLink,
    /// "ups@host:port".
    pub target: String,
    pub values: Option<UpsValues>,
    pub updated_at: Option<i64>,
    pub countdown: Option<Countdown>,
    /// The user cancelled the countdown; it stays off until the power is back.
    pub cancelled: bool,
    pub password_set: bool,
    pub power: PowerCapabilities,
    /// Recent events, newest last (at most [`UPS_LOG_MAX`]).
    #[serde(default)]
    pub events: Vec<UpsLogEntry>,
    #[serde(default)]
    pub self_test: UpsSelfTest,
    /// Runtime learned from real discharges (None until one was seen).
    #[serde(default)]
    pub calibration: Option<RuntimeCalibration>,
}

pub const UPS_LOG_MAX: usize = 200;
/// The longest entry, in characters.
pub const UPS_LOG_TEXT_MAX: usize = 2000;

/// The UPS self-test as this program saw it. NUT shows `ups.test.result` only for a while
/// after a test ("Done and passed"), then "No test initiated" again, so the last result and
/// its time are kept by the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpsSelfTest {
    /// As NUT words it ("Done and passed"…); empty before the first result.
    pub last_result: String,
    pub last_at: Option<i64>,
    /// A test is running (started here, or reported "In progress").
    pub running_since: Option<i64>,
}

impl UpsSelfTest {
    /// "passed" / "warning" / "error" / "aborted" from NUT's wording.
    pub fn outcome(&self) -> &'static str {
        let r = self.last_result.to_ascii_lowercase();
        if r.contains("passed") {
            "passed"
        } else if r.contains("warning") {
            "warning"
        } else if r.contains("error") {
            "error"
        } else if r.contains("abort") {
            "aborted"
        } else {
            ""
        }
    }
}

/// A test result worth keeping (not "No test initiated" / "In progress" / empty).
pub fn final_test_result(raw: &str) -> bool {
    let r = raw.trim().to_ascii_lowercase();
    !(r.is_empty() || r.starts_with("no test") || r.contains("in progress"))
}

impl UpsStatus {
    pub fn log(&mut self, ts: i64, level: &str, text: impl Into<String>) {
        self.events.push(UpsLogEntry {
            ts,
            level: level.into(),
            // Parts of it are the server's words, and all of them travel in one frame.
            text: truncate_chars(&sanitize(&text.into(), false), UPS_LOG_TEXT_MAX),
        });
        let n = self.events.len();
        if n > UPS_LOG_MAX {
            self.events.drain(..n - UPS_LOG_MAX);
        }
    }
}

impl UpsStatus {
    pub fn render(&self, now: i64) -> String {
        let mut o = String::new();
        let link = match &self.link {
            UpsLink::Off => "off".to_string(),
            UpsLink::Connecting => "connecting".to_string(),
            UpsLink::Connected => "connected".to_string(),
            UpsLink::Failed(e) => format!("failed: {e}"),
        };
        o.push_str(&format!("state     {link}\n"));
        if !self.target.is_empty() {
            o.push_str(&format!("ups       {}\n", self.target));
        }
        if let Some(v) = &self.values {
            let f = |x: Option<f64>, unit: &str| x.map(|v| format!("{v:.1}{unit}")).unwrap_or_else(|| "-".into());
            o.push_str(&format!("status    {}\n", v.status));
            o.push_str(&format!(
                "battery   {}  runtime {}  load {}\n",
                f(v.battery_charge, " %"),
                v.battery_runtime
                    .map(|r| format!("{:.0} min", r / 60.0))
                    .unwrap_or_else(|| "-".into()),
                f(v.load, " %")
            ));
            if let (Some(r), Some(c)) = (v.runtime_calibrated, self.calibration) {
                o.push_str(&format!(
                    "learned   runtime {:.0} min (from {} discharge(s); the shorter one is used for shutdown)\n",
                    r / 60.0,
                    c.discharges
                ));
            }
            o.push_str(&format!(
                "input     {}  {}   output {}\n",
                f(v.input_voltage, " V"),
                f(v.input_frequency, " Hz"),
                f(v.output_voltage, " V")
            ));
            if let Some(r) = v.var("ups.test.result") {
                o.push_str(&format!("self-test {r}\n"));
            }
            if let Some(m) = &v.model {
                o.push_str(&format!("model     {} {m}\n", v.manufacturer.as_deref().unwrap_or("")));
            }
        }
        if let Some(t) = self.updated_at {
            o.push_str(&format!("updated   {}s ago\n", (now - t).max(0)));
        }
        if self.self_test.running_since.is_some() {
            o.push_str("last test running\n");
        } else if let Some(at) = self.self_test.last_at {
            o.push_str(&format!(
                "last test {} ({} min ago)\n",
                self.self_test.last_result,
                (now - at).max(0) / 60
            ));
        }
        if let Some(c) = &self.countdown {
            o.push_str(&format!(
                "COUNTDOWN {:?} in {} s, {} (nlm-cli ups cancel)\n",
                c.action,
                c.remaining_secs,
                match c.reason {
                    CountdownReason::LowBattery => "battery low",
                    CountdownReason::LinkLost => "UPS connection lost during a power failure",
                }
            ));
        }
        if self.cancelled {
            o.push_str("shutdown  cancelled by the user until the power is back\n");
        }
        o
    }
}

/// One history row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UpsSample {
    pub ts: i64,
    pub status: String,
    pub input_voltage: Option<f64>,
    pub output_voltage: Option<f64>,
    pub load: Option<f64>,
    pub charge: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UpsStats {
    pub samples: u64,
    pub min_input_voltage: Option<f64>,
    pub max_input_voltage: Option<f64>,
    pub avg_input_voltage: Option<f64>,
    pub max_load: Option<f64>,
    pub avg_load: Option<f64>,
    pub min_charge: Option<f64>,
    #[serde(default)]
    pub avg_charge: Option<f64>,
    /// Times the UPS went on battery.
    pub outages: u64,
    /// Seconds on battery (from the samples).
    pub on_battery_secs: u64,
}

/// Longest step between two history samples that still counts as continuous data: the
/// history keeps a sample at least every 10 minutes, more often while on battery.
pub const HISTORY_GAP_SECS: i64 = 15 * 60;

fn on_battery(s: &UpsSample) -> bool {
    s.status.split_whitespace().any(|w| w == "OB")
}

/// Outages and time on battery from samples in time order. A gap longer than
/// [`HISTORY_GAP_SECS`] after an on-battery sample is not counted (the UPS switched off,
/// or the service was not running): only what the samples show.
pub fn outages(samples: &[UpsSample]) -> (u64, u64) {
    let ob = on_battery;
    let mut count = 0;
    let mut secs = 0;
    for w in samples.windows(2) {
        if ob(&w[1]) && !ob(&w[0]) {
            count += 1;
        }
        let step = w[1].ts - w[0].ts;
        if ob(&w[0]) && step <= HISTORY_GAP_SECS {
            secs += step.max(0) as u64;
        }
    }
    if samples.first().is_some_and(ob) {
        count += 1;
    }
    (count, secs)
}

/// Remaining runtime learned from real discharges, used when the UPS's own estimate
/// (`battery.runtime`) is too optimistic (seen: 40 minutes predicted, 30 real).
///
/// Model: the battery delivers a fixed amount of "load × time" per percent of charge,
/// `k` (load-% · seconds per charge-%). From a discharge, `k = Σ load·dt / charge drop`;
/// remaining runtime = `k × charge / load`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct RuntimeCalibration {
    pub k: f64,
    /// Discharges learned from.
    pub discharges: u32,
    /// End of the last discharge learned from (unix seconds).
    pub last_at: i64,
}

/// A discharge must take at least this much charge to be used.
const MIN_DROP: f64 = 30.0;
/// Below this load the estimate uses this (an idle UPS would divide by ~0).
const MIN_LOAD: f64 = 5.0;
/// Weight of a new discharge against what was learned before.
const LEARN_WEIGHT: f64 = 0.5;

impl RuntimeCalibration {
    /// Learned from every usable discharge in `samples` (time order), oldest first.
    pub fn from_history(samples: &[UpsSample]) -> Option<Self> {
        let mut c = Self::default();
        for (end, k) in discharges(samples) {
            c.learn(end, k);
        }
        (c.discharges > 0).then_some(c)
    }

    /// Learns the discharges in `samples` that ended after the last one learned; whether
    /// anything changed.
    /// Nothing learned, and discharges ending before `at` are never learned (a new battery).
    /// Stored instead of deleting the calibration, so the history is not learned again.
    pub fn reset_at(at: i64) -> Self {
        Self {
            k: 0.0,
            discharges: 0,
            last_at: at,
        }
    }

    pub fn update_from(&mut self, samples: &[UpsSample]) -> bool {
        let before = self.discharges;
        for (end, k) in discharges(samples) {
            if end > self.last_at {
                self.learn(end, k);
            }
        }
        self.discharges != before
    }

    /// One more discharge ending at `at` with constant `k`.
    pub fn learn(&mut self, at: i64, k: f64) {
        if !(k.is_finite() && k > 0.0) {
            return;
        }
        self.k = if self.discharges == 0 {
            k
        } else {
            self.k * (1.0 - LEARN_WEIGHT) + k * LEARN_WEIGHT
        };
        self.discharges += 1;
        self.last_at = at;
    }

    /// Seconds left at `charge` % and `load` %; None before anything was learned.
    pub fn estimate(&self, charge: f64, load: f64) -> Option<f64> {
        (self.discharges > 0 && self.k > 0.0).then(|| self.k * charge.max(0.0) / load.max(MIN_LOAD))
    }
}

/// `(end, k)` of every usable discharge: a run of on-battery samples with no gap in it,
/// followed by a later sample (it is over), that took at least [`MIN_DROP`] % of charge.
/// When the run ends in a gap with the charge at 10 % or less, the UPS ran empty: the
/// drop counts down to 0 %. A gap at a higher charge (this PC shut down) counts only what
/// was measured.
fn discharges(samples: &[UpsSample]) -> Vec<(i64, f64)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < samples.len() {
        if !on_battery(&samples[i]) {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i;
        let mut broken = false;
        while j + 1 < samples.len() && on_battery(&samples[j + 1]) {
            if samples[j + 1].ts - samples[j].ts > HISTORY_GAP_SECS {
                broken = true;
            }
            j += 1;
        }
        i = j + 1;
        let Some(next) = samples.get(j + 1) else { break }; // still on battery
        if broken {
            continue;
        }
        let run = &samples[start..=j];
        let first = run[0]
            .charge
            .or_else(|| start.checked_sub(1).and_then(|p| samples[p].charge));
        let last = &run[run.len() - 1];
        let (Some(c0), Some(c1)) = (first, last.charge) else {
            continue;
        };
        // The low-battery flag alone is not enough: NUT shuts this PC down at LB, which many
        // UPSes raise at 20–30 %.
        let died = next.ts - last.ts > HISTORY_GAP_SECS && c1 <= 10.0;
        let c_end = if died { 0.0 } else { c1 };
        let drop = c0 - c_end;
        if drop < MIN_DROP {
            continue;
        }
        let mut energy = 0.0;
        let mut load = run.iter().find_map(|s| s.load);
        for w in run.windows(2) {
            load = w[0].load.or(load);
            if let Some(l) = load {
                energy += l * (w[1].ts - w[0].ts).max(0) as f64;
            }
        }
        if energy > 0.0 {
            out.push((last.ts, energy / drop));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{outages, Countdown, CountdownReason, RuntimeCalibration, ShutdownPolicy, StopAction, UpsSample};
    use super::{UpsConfig, UpsStatus};

    /// A configuration saved before `on_link_loss` existed has it on; a saved "off" stays.
    #[test]
    fn link_loss_is_on_in_older_configurations() {
        assert!(ShutdownPolicy::default().on_link_loss);
        let old = r#"{"enabled":true,"host":"nas","shutdown":{"enabled":true,"delay_secs":15,"trust_fsd":true}}"#;
        let c: UpsConfig = serde_json::from_str(old).unwrap();
        assert!(c.shutdown.on_link_loss && c.shutdown.trust_fsd);
        assert_eq!(c.shutdown.delay_secs, 15);
        let off: ShutdownPolicy = serde_json::from_str(r#"{"on_link_loss":false}"#).unwrap();
        assert!(!off.on_link_loss);
        let again: ShutdownPolicy = serde_json::from_str(&serde_json::to_string(&off).unwrap()).unwrap();
        assert_eq!(again, off);
    }

    /// Messages of a service without `reason` / `remaining_ms` can be read.
    #[test]
    fn older_countdown_messages_can_be_read() {
        let c: Countdown = serde_json::from_str(r#"{"action":"hibernate","remaining_secs":12}"#).unwrap();
        assert_eq!(
            (c.action, c.remaining_secs, c.reason, c.remaining_ms),
            (StopAction::Hibernate, 12, CountdownReason::LowBattery, 0)
        );
        let new = Countdown {
            reason: CountdownReason::LinkLost,
            remaining_ms: 11_500,
            ..c
        };
        let j = serde_json::to_string(&new).unwrap();
        assert!(j.contains(r#""reason":"link_lost""#), "{j}");
        assert_eq!(serde_json::from_str::<Countdown>(&j).unwrap(), new);
    }

    /// `nlm-cli ups` says why the countdown runs.
    #[test]
    fn the_status_text_names_the_reason() {
        let text = |reason| {
            UpsStatus {
                countdown: Some(Countdown {
                    action: StopAction::Shutdown,
                    remaining_secs: 9,
                    reason,
                    remaining_ms: 8_200,
                }),
                ..Default::default()
            }
            .render(0)
        };
        assert!(text(CountdownReason::LowBattery).contains("in 9 s, battery low"));
        assert!(text(CountdownReason::LinkLost).contains("in 9 s, UPS connection lost"));
    }

    fn smp(ts: i64, status: &str, load: f64, charge: f64) -> UpsSample {
        UpsSample {
            ts,
            status: status.into(),
            load: Some(load),
            charge: Some(charge),
            ..Default::default()
        }
    }

    /// An outage as the history recorded it (thinned out by `nlm-cli ups
    /// history`; the 70 % sample stands for the ones in between): on battery from 100 %,
    /// about 15 % load, the UPS cut off after the last sample (8 %, LB), samples again two
    /// hours later.
    fn recorded_outage() -> Vec<UpsSample> {
        vec![
            smp(1_700_203_266, "OL", 17.0, 100.0),
            smp(1_700_210_259, "OB", 15.0, 100.0),
            smp(1_700_210_261, "OB DISCHRG", 15.0, 100.0),
            smp(1_700_210_271, "OB DISCHRG", 15.0, 92.0),
            smp(1_700_210_871, "OB DISCHRG", 15.0, 70.0),
            smp(1_700_211_422, "OB DISCHRG", 16.0, 47.0),
            smp(1_700_212_051, "OB DISCHRG LB", 15.0, 10.0),
            smp(1_700_212_065, "ALARM OB DISCHRG LB", 17.0, 8.0),
            smp(1_700_219_905, "OL CHRG LB", 28.0, 1.0),
            smp(1_700_224_049, "OL CHRG LB", 41.0, 8.0),
        ]
    }

    /// Time on battery stops at the last on-battery sample when the history then has a long
    /// gap (the UPS switched off): not the two hours until the power was back.
    #[test]
    fn time_on_battery_ignores_the_gap_after_the_ups_died() {
        let (count, secs) = outages(&recorded_outage());
        assert_eq!(count, 1);
        assert_eq!(secs, 1_700_212_065 - 1_700_210_259);
    }

    /// Learned from that outage, the estimate at its load is its real length (about 30
    /// minutes), not the 40 the UPS predicted.
    #[test]
    fn runtime_is_learned_from_a_real_discharge() {
        let c = RuntimeCalibration::from_history(&recorded_outage()).unwrap();
        assert_eq!(c.discharges, 1);
        let est = c.estimate(100.0, 15.5).unwrap();
        assert!((1700.0..1950.0).contains(&est), "{est}");
        // Half the charge, half the time; twice the load, half the time.
        assert!((c.estimate(50.0, 15.5).unwrap() - est / 2.0).abs() < 1.0);
        assert!((c.estimate(100.0, 31.0).unwrap() - est / 2.0).abs() < 1.0);
        // Never divides by an idle load.
        assert!(c.estimate(100.0, 0.0).unwrap().is_finite());
    }

    /// Discharges that say little are not used: too shallow, still going on, or a gap in the
    /// middle. A gap after a high charge (the PC shut itself down) does not count as "empty".
    #[test]
    fn unusable_discharges_are_skipped() {
        let shallow = vec![
            smp(0, "OL", 20.0, 100.0),
            smp(10, "OB", 20.0, 100.0),
            smp(600, "OB", 20.0, 85.0),
            smp(610, "OL", 20.0, 85.0),
        ];
        assert_eq!(RuntimeCalibration::from_history(&shallow), None);
        let ongoing = vec![
            smp(0, "OL", 20.0, 100.0),
            smp(10, "OB", 20.0, 100.0),
            smp(900, "OB", 20.0, 40.0),
        ];
        assert_eq!(RuntimeCalibration::from_history(&ongoing), None);
        let hole = vec![
            smp(0, "OB", 20.0, 100.0),
            smp(3000, "OB", 20.0, 40.0),
            smp(3010, "OL", 20.0, 40.0),
        ];
        assert_eq!(RuntimeCalibration::from_history(&hole), None);
        // Shut down by us at 50 %: measured to 50 %, not to empty.
        let ours = vec![
            smp(0, "OB", 20.0, 100.0),
            smp(600, "OB", 20.0, 75.0),
            smp(1200, "OB", 20.0, 50.0),
            smp(9000, "OL CHRG", 20.0, 50.0),
        ];
        let c = RuntimeCalibration::from_history(&ours).unwrap();
        assert!((c.estimate(100.0, 20.0).unwrap() - 2400.0).abs() < 1.0);
        // NUT's own shutdown at the UPS's low-battery flag (raised at 25 % here): the PC went
        // off, the UPS did not run empty.
        let at_lb = vec![
            smp(0, "OB", 20.0, 100.0),
            smp(900, "OB", 20.0, 50.0),
            smp(1350, "OB LB", 20.0, 25.0),
            smp(9000, "OL CHRG", 20.0, 25.0),
        ];
        let c = RuntimeCalibration::from_history(&at_lb).unwrap();
        assert!((c.estimate(100.0, 20.0).unwrap() - 1800.0).abs() < 1.0);
    }

    /// What the control center shows as "runtime": the shorter estimate, and whether it is
    /// the learned one.
    #[test]
    fn shown_runtime_is_the_shorter_one() {
        let v = |ups: Option<f64>, learned: Option<f64>| super::UpsValues {
            battery_runtime: ups,
            runtime_calibrated: learned,
            ..Default::default()
        };
        assert_eq!(v(Some(2400.0), Some(1800.0)).runtime(), Some((1800.0, true)));
        assert_eq!(v(Some(1500.0), Some(1800.0)).runtime(), Some((1500.0, false)));
        assert_eq!(v(None, Some(1800.0)).runtime(), Some((1800.0, true)));
        assert_eq!(v(Some(2400.0), None).runtime(), Some((2400.0, false)));
        assert_eq!(v(None, None).runtime(), None);
    }

    /// Later discharges move the estimate (the battery ages), smoothed.
    #[test]
    fn calibration_follows_the_battery() {
        let mut c = RuntimeCalibration::default();
        assert_eq!(c.estimate(100.0, 20.0), None);
        c.learn(100, 400.0);
        c.learn(200, 200.0);
        assert_eq!((c.discharges, c.last_at), (2, 200));
        assert!((c.k - 300.0).abs() < 1e-9);
    }

    /// After each outage the service looks at the recent history again: a discharge is
    /// learned once, however often it is seen.
    #[test]
    fn each_discharge_is_learned_once() {
        let h = recorded_outage();
        let mut c = RuntimeCalibration::default();
        assert!(c.update_from(&h));
        let once = c;
        assert!(!c.update_from(&h));
        assert_eq!(c, once);
    }

    /// A reset (new battery) forgets what was learned and every discharge before it, so the
    /// old battery's history is not learned again (at start or on the next check).
    #[test]
    fn reset_forgets_older_discharges() {
        let h = recorded_outage();
        let end = h.last().unwrap().ts;
        let c = RuntimeCalibration::reset_at(end + 1);
        assert_eq!(c.estimate(100.0, 20.0), None);
        let mut again = c;
        assert!(!again.update_from(&h), "the old battery's outage is not learned again");
        assert_eq!(again, c);
        // A discharge after the reset is learned.
        let later: Vec<UpsSample> = h
            .iter()
            .map(|x| UpsSample {
                ts: x.ts + 86_400,
                ..x.clone()
            })
            .collect();
        assert!(again.update_from(&later));
        assert!(again.estimate(100.0, 20.0).is_some());
    }

    /// Command names come from the NUT server (LIST CMD) and end up on an elevated command
    /// line: only NUT's own name characters are accepted.
    #[test]
    fn command_names() {
        for good in ["test.battery.start.quick", "beeper.disable", "load-off_x"] {
            assert!(super::is_command_name(good), "{good}");
        }
        for bad in [
            "",
            "x --result C:\\x",
            "a\"b",
            "a\r\nb",
            "a b",
            "a/b",
            "測試",
            &"a".repeat(65),
        ] {
            assert!(!super::is_command_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn self_test_schedule() {
        let s = super::SelfTestSchedule {
            enabled: true,
            every_days: 7,
            at_minute: 3 * 60,
            deep: false,
        };
        let off = 8 * 3600; // UTC+8
                            // 03:00 local (UTC+8) is 19:00 UTC the day before.
        let day: i64 = 1_795_305_600; // a UTC midnight
        let slot = day + 19 * 3600;
        assert!(!s.due(None, slot - 60, off), "not before the time");
        assert!(s.due(None, slot + 60, off), "first one at the time");
        assert!(
            !s.due(None, slot + 2 * 3600, off),
            "turned on later in the day: next time"
        );
        assert!(!s.due(Some(slot), slot + 86_400 + 60, off), "a day later: not yet");
        assert!(s.due(Some(slot), slot + 7 * 86_400 + 60, off), "a week later");
        assert!(
            s.due(Some(slot), slot + 7 * 86_400 + 5 * 3600, off),
            "made up after a sleep"
        );
        assert!(
            !s.due(Some(slot), slot + 7 * 86_400 + 7 * 3600, off),
            "too late: the next day"
        );
        assert!(!super::SelfTestSchedule { enabled: false, ..s }.due(None, slot + 60, off));
        assert!(super::SelfTestSchedule { every_days: 0, ..s }.issue().is_some());
        assert_eq!(
            super::SelfTestSchedule { deep: true, ..s }.command(),
            "test.battery.start.deep"
        );
    }

    fn weekly() -> (super::SelfTestSchedule, i64, i64) {
        let s = super::SelfTestSchedule {
            enabled: true,
            every_days: 7,
            at_minute: 3 * 60,
            deep: false,
        };
        // 03:00 at UTC+8 after a UTC midnight, a week after the last test.
        (s, 1_795_305_600 + 19 * 3600, 8 * 3600)
    }

    /// A reported charge under 90% holds a scheduled test back; no usable figure does not.
    #[test]
    fn self_test_charge_threshold() {
        use super::self_test_charge_ok as ok;
        assert_eq!(super::SELF_TEST_MIN_CHARGE, 90.0);
        for low in [89.0, 89.9, 89.999, 0.0, -1.0, -1e300, f64::MIN] {
            assert!(!ok(Some(low)), "{low}");
        }
        for enough in [90.0, 90.1, 100.0, 150.0, 1e300] {
            assert!(ok(Some(enough)), "{enough}");
        }
        // Not a report: as before the check existed.
        for none in [None, Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
            assert!(ok(none), "{none:?}");
        }
    }

    #[test]
    fn a_due_self_test_waits_for_the_charge() {
        use super::SelfTestStep::*;
        let (s, slot, off) = weekly();
        let last = Some(slot - 7 * 86_400);
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot - 60, off, Some(50.0), false), Idle, "not due yet");
        assert_eq!(g.step(&s, last, slot + 60, off, Some(89.0), false), Wait);
        assert_eq!(g.step(&s, last, slot + 120, off, Some(89.9), false), Wait);
        // Charging: it starts with the first reading at the threshold.
        assert_eq!(g.step(&s, last, slot + 3 * 3600, off, Some(90.0), false), Start);
        // Started: the caller stores the time, and it is not due again.
        let last = Some(slot + 3 * 3600);
        assert_eq!(g.step(&s, last, slot + 3 * 3600 + 2, off, Some(40.0), false), Idle);

        let mut g = super::SelfTestGate::default();
        let last = Some(slot - 7 * 86_400);
        assert_eq!(
            g.step(&s, last, slot + 60, off, Some(90.0), false),
            Start,
            "enough at once"
        );
        let mut g = super::SelfTestGate::default();
        assert_eq!(
            g.step(&s, last, slot + 60, off, None, false),
            Start,
            "no charge reported"
        );
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(f64::NAN), false), Start);
    }

    /// A reading without a charge (the driver restarts) does not release a test that is
    /// held back: it waits for a figure at the threshold, or is given up.
    #[test]
    fn a_held_self_test_is_not_released_without_a_charge() {
        use super::SelfTestStep::*;
        let (s, slot, off) = weekly();
        let last = Some(slot - 7 * 86_400);
        let grace = super::SELF_TEST_GRACE_SECS;
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(50.0), false), Wait);
        for none in [None, Some(f64::NAN), Some(f64::INFINITY)] {
            assert_eq!(g.step(&s, last, slot + 90, off, none, false), Wait, "{none:?}");
        }
        assert_eq!(g.step(&s, last, slot + 120, off, Some(60.0), false), Wait);
        assert_eq!(g.step(&s, last, slot + 150, off, None, false), Wait);
        assert_eq!(g.step(&s, last, slot + 3600, off, Some(90.0), false), Start);
        // No figure for the rest of the make-up time: given up, once.
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(50.0), false), Wait);
        assert_eq!(g.step(&s, last, slot + 3600, off, None, false), Wait);
        assert_eq!(g.step(&s, last, slot + grace - 1, off, None, false), Wait);
        assert_eq!(g.step(&s, last, slot + grace, off, None, false), GaveUp);
        assert_eq!(g.step(&s, last, slot + grace + 1, off, None, false), Idle);
    }

    /// The UPS reported a charge before: a reading without one (the service has just started,
    /// the driver restarts) does not start a due test. One that never did is tested.
    #[test]
    fn a_ups_known_to_report_its_charge_is_waited_for() {
        use super::SelfTestStep::*;
        let (s, slot, off) = weekly();
        let grace = super::SELF_TEST_GRACE_SECS;
        for last in [Some(slot - 7 * 86_400), None] {
            for none in [None, Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
                let mut g = super::SelfTestGate::default();
                assert_eq!(g.step(&s, last, slot + 60, off, none, false), Start, "{none:?}");
                let mut g = super::SelfTestGate::default();
                assert_eq!(g.step(&s, last, slot - 1, off, none, true), Idle, "not due yet");
                assert_eq!(g.step(&s, last, slot + 60, off, none, true), Wait, "{none:?}");
                assert_eq!(g.step(&s, last, slot + 90, off, Some(89.9), true), Wait);
                assert_eq!(g.step(&s, last, slot + 3 * 3600, off, none, true), Wait);
                assert_eq!(g.step(&s, last, slot + grace - 1, off, Some(90.0), true), Start);
                // Without a figure until the end: given up, once.
                let mut g = super::SelfTestGate::default();
                assert_eq!(g.step(&s, last, slot + 60, off, none, true), Wait);
                assert_eq!(g.step(&s, last, slot + grace - 1, off, none, true), Wait);
                assert_eq!(g.step(&s, last, slot + grace, off, none, true), GaveUp);
                assert_eq!(g.step(&s, last, slot + grace + 1, off, none, true), Idle);
            }
        }
        // A figure decides alone, whatever was known before.
        let last = Some(slot - 7 * 86_400);
        for (charge, step) in [(90.0, Start), (89.9, Wait), (0.0, Wait), (-1.0, Wait)] {
            for known in [false, true] {
                let mut g = super::SelfTestGate::default();
                assert_eq!(g.step(&s, last, slot + 60, off, Some(charge), known), step, "{charge}");
            }
        }
        // The first test of a schedule is still due for an hour only.
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, None, slot + 2 * 3600, off, None, true), Idle);
        // Another schedule, or none: the held one is dropped.
        for other in [
            super::SelfTestSchedule { at_minute: 900, ..s },
            super::SelfTestSchedule { enabled: false, ..s },
        ] {
            let mut g = super::SelfTestGate::default();
            assert_eq!(g.step(&s, last, slot + 60, off, None, true), Wait);
            assert_eq!(g.step(&other, last, slot + grace, off, None, true), Idle);
        }
    }

    #[test]
    fn what_counts_as_a_reported_charge() {
        for yes in [0.0, -1.0, 55.5, 100.0, f64::MAX] {
            assert!(super::charge_reported(Some(yes)), "{yes}");
        }
        for no in [None, Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
            assert!(!super::charge_reported(no), "{no:?}");
        }
    }

    #[test]
    fn a_self_test_held_back_too_long_is_given_up_once() {
        use super::SelfTestStep::*;
        let (s, slot, off) = weekly();
        let last = Some(slot - 7 * 86_400);
        let grace = super::SELF_TEST_GRACE_SECS;
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(30.0), false), Wait);
        assert_eq!(g.step(&s, last, slot + grace - 1, off, Some(89.0), false), Wait);
        assert_eq!(g.step(&s, last, slot + grace, off, Some(89.0), false), GaveUp);
        // Once, and not started late either, whatever the charge.
        for (dt, charge) in [(1, 89.0), (2, 100.0), (3600, 100.0), (12 * 3600, 20.0)] {
            assert_eq!(
                g.step(&s, last, slot + grace + dt, off, Some(charge), false),
                Idle,
                "{dt}"
            );
        }
        // The next scheduled time: again, and once more at most.
        let next = slot + 86_400;
        assert_eq!(g.step(&s, last, next + 60, off, Some(95.0), false), Start);
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(30.0), false), Wait);
        assert_eq!(g.step(&s, last, next + 60, off, Some(30.0), false), GaveUp);
        assert_eq!(g.step(&s, last, next + 61, off, Some(30.0), false), Wait);
        assert_eq!(g.step(&s, last, next + grace + 5, off, Some(30.0), false), GaveUp);
        assert_eq!(g.step(&s, last, next + grace + 6, off, Some(30.0), false), Idle);
        // Enough charge in time: nothing was given up.
        let mut g = super::SelfTestGate::default();
        assert_eq!(
            g.step(&s, last, slot + grace + 60, off, Some(100.0), false),
            Idle,
            "missed, not held"
        );
    }

    /// The first test of a schedule is due for an hour only; held back for the charge, it
    /// keeps the whole make-up time.
    #[test]
    fn a_first_self_test_held_back_keeps_its_time() {
        use super::SelfTestStep::*;
        let (s, slot, off) = weekly();
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, None, slot + 60, off, Some(60.0), false), Wait);
        assert_eq!(g.step(&s, None, slot + 2 * 3600, off, Some(60.0), false), Wait);
        assert_eq!(g.step(&s, None, slot + 2 * 3600 + 1, off, Some(91.0), false), Start);
        // Turned on later in the day with a low charge: still the next time.
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, None, slot + 2 * 3600, off, Some(60.0), false), Idle);
    }

    #[test]
    fn a_changed_schedule_drops_the_held_test() {
        use super::SelfTestStep::*;
        let (s, slot, off) = weekly();
        let last = Some(slot - 7 * 86_400);
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(30.0), false), Wait);
        let later = super::SelfTestSchedule {
            at_minute: 15 * 60,
            ..s
        };
        assert_eq!(g.step(&later, last, slot + 3600, off, Some(100.0), false), Idle);
        assert_eq!(
            g.step(&later, last, slot + 12 * 3600 + 60, off, Some(100.0), false),
            Start
        );
        // Turned off while held: nothing is reported.
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(30.0), false), Wait);
        let off_now = super::SelfTestSchedule { enabled: false, ..s };
        assert_eq!(g.step(&off_now, last, slot + 7 * 3600, off, Some(30.0), false), Idle);
        assert_eq!(g.step(&s, last, slot + 8 * 3600, off, Some(30.0), false), Idle);
        // The clock was set back: nothing either, and no panic at the extremes.
        let mut g = super::SelfTestGate::default();
        assert_eq!(g.step(&s, last, slot + 60, off, Some(30.0), false), Wait);
        assert_eq!(g.step(&s, last, slot - 3600, off, Some(30.0), false), Idle);
        for now in [i64::MIN / 4, 0, i64::MAX / 4] {
            let mut g = super::SelfTestGate::default();
            let _ = g.step(&s, last, slot + 60, off, Some(30.0), false);
            let _ = g.step(&s, last, now, off, Some(30.0), false);
            let _ = g.step(&s, Some(now), now, off, Some(f64::NAN), false);
        }
    }

    #[test]
    fn identity_prefers_the_serial() {
        let v = |pairs: &[(&str, &str)]| {
            let mut vars: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            vars.sort();
            super::UpsValues {
                vars,
                ..Default::default()
            }
        };
        assert_eq!(
            v(&[("ups.serial", "ABC123"), ("ups.model", "X")]).identity().as_deref(),
            Some("serial:ABC123")
        );
        // Placeholder serials do not count; maker and model then.
        assert_eq!(
            v(&[
                ("ups.serial", "000000"),
                ("ups.mfr", "CyberPower"),
                ("ups.model", "CP1500")
            ])
            .identity()
            .as_deref(),
            Some("model:CyberPower|CP1500")
        );
        assert_eq!(v(&[("ups.serial", "unknown")]).identity(), None);
    }

    use super::*;

    fn s(ts: i64, status: &str) -> UpsSample {
        UpsSample {
            ts,
            status: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn status_change_texts() {
        assert_eq!(
            status_change_text("OL CHRG", "OL", true),
            "市電・充電中 → 市電（OL CHRG → OL）"
        );
        assert_eq!(status_change_level("OL", "OB DISCHRG"), "warning");
        assert_eq!(status_change_level("OB DISCHRG", "OL CHRG"), "info");
        assert_eq!(status_change_level("OB", "OB LB"), "error");
    }

    #[test]
    fn outage_counting() {
        let v = [
            s(0, "OL"),
            s(10, "OB DISCHRG"),
            s(70, "OB LB"),
            s(100, "OL CHRG"),
            s(200, "OB"),
            s(260, "OL"),
        ];
        assert_eq!(outages(&v), (2, 150));
        assert_eq!(outages(&[s(0, "OB"), s(5, "OL")]), (1, 5));
        assert_eq!(outages(&[]), (0, 0));
    }

    #[test]
    fn values_helpers() {
        let v = UpsValues {
            vars: vec![
                ("battery.date".into(), "2001/09/25".into()),
                ("battery.mfr.date".into(), "2022/03/01".into()),
                ("input.transfer.high".into(), "294".into()),
            ],
            ..Default::default()
        };
        assert_eq!(v.var_num("input.transfer.high"), Some(294.0));
        assert_eq!(v.var("nope"), None);
        let (age, raw) = v.battery_age((2026, 3, 1)).unwrap();
        assert_eq!((age, raw.as_str()), (4.0, "2022/03/01"));
        assert_eq!(parse_nut_date("06/30/21"), Some((2021, 6, 30)));
        assert_eq!(status_words("OL CHRG", true), vec!["市電", "充電中"]);
        let mut st = UpsStatus::default();
        for i in 0..UPS_LOG_MAX as i64 + 10 {
            st.log(i, "info", "x");
        }
        assert_eq!((st.events.len(), st.events[0].ts), (UPS_LOG_MAX, 10));
    }

    #[test]
    fn config_checks() {
        let mut c = UpsConfig::default();
        assert_eq!(c.issue(), None, "off: nothing to check");
        c.enabled = true;
        assert!(c.issue().is_some());
        c.host = "192.168.137.92".into();
        assert_eq!(c.issue(), None);
        c.ups_name = "ups; LIST".into();
        assert!(c.issue().is_some());
    }

    /// Design §3.7: the limits themselves are allowed, one beyond is not.
    #[test]
    fn shutdown_numbers_have_limits() {
        let limits = [
            (ShutdownNumber::BatteryPercent, 1, 100),
            (ShutdownNumber::RuntimeSecs, 30, 7200),
            (ShutdownNumber::DelaySecs, 10, 3600),
        ];
        assert_eq!(limits.map(|l| l.0), ShutdownNumber::ALL);
        for (n, min, max) in limits {
            assert_eq!(n.range(), min..=max);
            // Also with monitoring off: the switch of the automatic shutdown decides.
            for monitoring in [true, false] {
                let with = |value: u32, on: bool| {
                    let mut c = UpsConfig {
                        enabled: monitoring,
                        host: "nas".into(),
                        ..Default::default()
                    };
                    c.shutdown.enabled = on;
                    *n.of(&mut c.shutdown) = value;
                    c
                };
                for good in [min, min + 1, max - 1, max] {
                    assert_eq!(with(good, true).issue(), None, "{n:?} {good}");
                }
                for bad in [0, min - 1, max + 1, u32::MAX] {
                    let c = with(bad, true);
                    let e = c.issue().unwrap_or_else(|| panic!("{n:?} {bad} accepted"));
                    // The text names the limits in use.
                    assert!(e.contains(&min.to_string()) && e.contains(&max.to_string()), "{e}");
                    assert_eq!(c.shutdown.out_of_range(), Some(n));
                    assert_eq!(with(bad, false).issue(), None, "{n:?} {bad}: not used while off");
                }
            }
        }
        assert_eq!(ShutdownPolicy::default().out_of_range(), None);
    }

    /// Only what is outside the limits changes, to the nearest limit, on or off.
    #[test]
    fn shutdown_numbers_are_moved_to_the_limits() {
        for on in [true, false] {
            let stored = ShutdownPolicy {
                enabled: on,
                battery_percent: 0,
                runtime_secs: u32::MAX,
                action: StopAction::Hibernate,
                delay_secs: 45,
                trust_fsd: true,
                on_link_loss: false,
            };
            let mut p = stored;
            assert_eq!(
                p.adjust(),
                [
                    Adjusted {
                        number: ShutdownNumber::BatteryPercent,
                        from: 0,
                        to: 1
                    },
                    Adjusted {
                        number: ShutdownNumber::RuntimeSecs,
                        from: u32::MAX,
                        to: 7200
                    },
                ]
            );
            let expected = ShutdownPolicy {
                battery_percent: 1,
                runtime_secs: 7200,
                ..stored
            };
            assert_eq!(p, expected);
            assert_eq!(p.adjust(), []);
            assert_eq!(p, expected);
        }
        for n in ShutdownNumber::ALL {
            let (min, max) = n.range().into_inner();
            for (from, to) in [(min - 1, min), (min, min), (max, max), (max + 1, max)] {
                let mut p = ShutdownPolicy::default();
                *n.of(&mut p) = from;
                assert_eq!(p.adjust().len(), usize::from(from != to));
                assert_eq!(*n.of(&mut p), to);
            }
        }
    }
}
