//! UPS monitoring through NUT (M6): configuration, the state the service reports, history
//! samples and statistics. The NUT protocol and the decision logic live in `nlm-nut`.

use serde::{Deserialize, Serialize};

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
        }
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
        let local = now + offset;
        let slot = local.div_euclid(86_400) * 86_400 + self.at_minute as i64 * 60 - offset;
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
        } else if self.shutdown.battery_percent > 100 {
            Some("UPS: battery threshold must be 0–100 %")
        } else if self.shutdown.delay_secs > 3600 {
            Some("UPS: countdown must be at most 3600 seconds")
        } else {
            self.self_test.issue()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Countdown {
    pub action: StopAction,
    pub remaining_secs: u64,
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
}

pub const UPS_LOG_MAX: usize = 200;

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
            text: text.into(),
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
                "COUNTDOWN {:?} in {} s (nlm-cli ups cancel)\n",
                c.action, c.remaining_secs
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

/// Outages and time on battery from samples in time order.
pub fn outages(samples: &[UpsSample]) -> (u64, u64) {
    let ob = |s: &UpsSample| s.status.split_whitespace().any(|w| w == "OB");
    let mut count = 0;
    let mut secs = 0;
    for w in samples.windows(2) {
        if ob(&w[1]) && !ob(&w[0]) {
            count += 1;
        }
        if ob(&w[0]) {
            secs += (w[1].ts - w[0].ts).max(0) as u64;
        }
    }
    if samples.first().is_some_and(ob) {
        count += 1;
    }
    (count, secs)
}

#[cfg(test)]
mod tests {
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
}
