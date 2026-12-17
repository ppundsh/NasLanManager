//! UPS page (M6, the features and layout of WinNUT-Client-RS with this app's interface): a
//! battery ring with the power-state indicators, the metric grid (WinNUT's rules for which
//! values to show), a live trend, the event list, device information, history charts
//! (voltages; load and charge) with statistics for 1 h – 1 year, instant commands, every NUT
//! variable, and the NUT connection and shutdown settings (applied through UAC).

use crate::bridge::{ConfigChange, UiCommand, UiEvent, UpsView};
use crate::form::{
    begin_card, begin_dialog, bounds, bw, card_header, chart_probe, donut, duration, end_card, end_dialog, event_icons,
    event_markers, field_row, fold_begin, fold_end, header_mid, row_label, seam, time_chart, value_rows, Built, El,
    Form, FormPage, Series, Tone,
};
use crate::inbox::{civil, full_time};
use crate::text::{tr, Lang};
use nlm_core::ups::{ShutdownPolicy, StopAction, UpsConfig, UpsLink, UpsSample, UpsStats, UpsStatus, UpsValues};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput as ti;
use nlm_fluent::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpsField {
    Host,
    Port,
    Name,
    User,
    Password,
    Poll,
    Battery,
    Runtime,
    Delay,
    /// Scheduled self-test: days between tests, time of day (HH:MM).
    TestDays,
    TestAt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsHit {
    CancelShutdown,
    Range(usize),
    Run(usize),
    Enabled,
    Test,
    Scan,
    UseHost(usize),
    UseDirect,
    ShutdownOn,
    Action(StopAction),
    /// Open a settings card for editing.
    Edit(Sect),
    Save,
    Cancel,
    /// List the UPS on the server in the box (the name search).
    FindNames,
    UseName(usize),
    /// Open / close the range menu of history chart i.
    RangeMenu(usize),
    /// Expand / collapse the instant commands.
    ToggleCmds,
    /// Show all events / only the latest.
    ToggleEvents,
    /// The expanded event list's scroll bar (dragged).
    EventsBar,
    /// Scheduled self-test on / off (saved at once).
    SelfTestOn,
    /// Quick (false) or full (true) scheduled test.
    TestKind(bool),
    /// A history chart was clicked: zoom in there.
    Zoom,
    /// Forget the learned runtime (new battery; elevated).
    ResetCalibration,
}

/// The settings cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sect {
    Conn,
    Shutdown,
    SelfTest,
}

fn hhmm(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

fn parse_hhmm(s: &str) -> Option<u16> {
    let (h, m) = s.split_once(':')?;
    let (h, m): (u16, u16) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// QNAP's network UPS (NUT) account: what its slaves log in with.
const QNAP_USER: &str = "admin";
const QNAP_PASSWORD: &str = "123456";

/// History lines as drawn, as fractions of their chart (two charts × two series).
type Shapes = Vec<Vec<(f32, f32)>>;

const RANGES: [u32; 6] = [1, 6, 24, 168, 720, 8760];
/// The live trend shows the last hour: what the history already has, then every poll.
const LIVE_SECS: i64 = 3600;
/// At most this many live points (an hour at a 2 s poll).
const LIVE_MAX: usize = 2000;
/// History charts can be zoomed (click) within the last week, which keeps every sample;
/// older history is thinned by the service.
const ZOOM_DAYS: i64 = 7;
/// The shortest period a drag can zoom to (seconds).
const ZOOM_MIN_SECS: i64 = 120;
/// (time, load, charge, input voltage).
type Live = (i64, Option<f64>, Option<f64>, Option<f64>);
const ACTIONS: [StopAction; 3] = [StopAction::Shutdown, StopAction::Hibernate, StopAction::Sleep];

pub struct UpsPage {
    lang: Lang,
    view: Option<UpsView>,
    /// Toggles and choices of the draft (the boxes hold the rest).
    enabled: bool,
    shutdown_on: bool,
    action: StopAction,
    test_on: bool,
    test_deep: bool,
    form: Form<UpsField>,
    range: usize,
    history: Option<(Vec<UpsSample>, UpsStats)>,
    test: Option<Result<Vec<String>, String>>,
    scan: Option<Result<Vec<String>, String>>,
    /// The subnet the last search covered ("192.168.137").
    scan_prefix: String,
    /// (time, load, charge, input voltage) from the status pushed by the service.
    live: Vec<Live>,
    pub utc_offset: i64,
    /// The settings card being edited.
    editing: Option<Sect>,
    names: Option<Result<Vec<String>, String>>,
    /// A command that acts on the power, waiting for its second click.
    confirm: Option<usize>,
    /// This instance is the UPS part of the Settings page (only the settings cards).
    settings_mode: bool,
    /// The range menu of history chart i is open.
    menu: Option<usize>,
    /// The instant-commands card is expanded.
    cmds_open: bool,
    events_all: bool,
    /// Expanded event list: scrolled by this much inside its card.
    events_scroll: i32,
    /// Where the expanded list is (content coordinates) and how far it scrolls, as last built.
    events_view: std::cell::Cell<Option<(Rect, i32)>>,
    /// The history charts show this period (zoomed by a click) instead of the range.
    zoom: Option<(i64, i64)>,
    /// Where the history charts are drawn: (x, width, t0, t1), for the zoom drag.
    chart_at: std::cell::Cell<Option<(i32, i32, i64, i64)>>,
    /// The history lines as last drawn (fractions of the chart; two charts × two series).
    shown: std::cell::RefCell<Shapes>,
    /// Their shape when the range was changed, until the new history arrives.
    morph_from: Option<Shapes>,
    /// The lines rearranging from that shape since then (Tor ui-design §5.5).
    morph: Option<(std::time::Instant, Shapes)>,
    /// A drag across a history chart: (x where it started, x now), window coordinates.
    select: Option<(i32, i32)>,
    commands: Option<Result<Vec<String>, String>>,
    ran: Option<Result<(), String>>,
    busy: bool,
    working: bool,
    result: Option<Result<Vec<String>, String>>,
    pub connected: bool,
    pub cmds: Vec<UiCommand>,
}

fn digits(c: char) -> bool {
    c.is_ascii_digit()
}

impl UpsPage {
    pub fn new(lang: Lang) -> Self {
        let mut p = Self {
            lang,
            view: None,
            enabled: false,
            shutdown_on: false,
            action: StopAction::Shutdown,
            test_on: false,
            test_deep: false,
            form: Form::default(),
            range: 1,
            history: None,
            test: None,
            scan: None,
            scan_prefix: String::new(),
            live: Vec::new(),
            utc_offset: 0,
            editing: None,
            names: None,
            confirm: None,
            settings_mode: false,
            menu: None,
            cmds_open: false,
            events_all: false,
            events_scroll: 0,
            events_view: std::cell::Cell::new(None),
            zoom: None,
            chart_at: std::cell::Cell::new(None),
            shown: std::cell::RefCell::new(Vec::new()),
            morph_from: None,
            morph: None,
            select: None,
            commands: None,
            ran: None,
            busy: false,
            working: false,
            result: None,
            connected: false,
            cmds: Vec::new(),
        };
        p.fill(&UpsConfig::default());
        p
    }

    /// The UPS settings shown on the Settings page.
    pub fn settings(lang: Lang) -> Self {
        let mut p = Self::new(lang);
        p.settings_mode = true;
        p
    }

    pub fn load(&mut self) {
        self.zoom = None;
        self.cmds.push(UiCommand::LoadUps(RANGES[self.range]));
    }

    /// The end of a drag across a history chart: the period dragged over becomes the
    /// charts' time axis (within the last week; at least [`ZOOM_MIN_SECS`]). A drag of a
    /// few pixels (a plain click) does nothing.
    fn zoom_to_selection(&mut self) {
        let (Some((a, b)), Some((cx, cw, t0, t1))) = (self.select.take(), self.chart_at.get()) else {
            return;
        };
        if (a - b).abs() < 6 {
            return;
        }
        let at = |x: i32| t0 + ((x - cx).clamp(0, cw) as i64 * (t1 - t0)) / cw.max(1) as i64;
        let now = now_secs();
        let (mut from, mut to) = (at(a.min(b)), at(a.max(b)));
        from = from.max(now - ZOOM_DAYS * 86_400);
        if to - from < ZOOM_MIN_SECS {
            let mid = (from + to) / 2;
            from = (mid - ZOOM_MIN_SECS / 2).max(t0);
            to = (from + ZOOM_MIN_SECS).min(t1.max(from + ZOOM_MIN_SECS));
        }
        self.zoom = Some((from, to));
        self.cmds.push(UiCommand::LoadUpsRange(from, to));
    }

    /// Right click: back to the whole range.
    pub fn unzoom(&mut self) -> bool {
        if self.zoom.take().is_none() {
            return false;
        }
        self.cmds.push(UiCommand::LoadUps(RANGES[self.range]));
        true
    }

    /// The last hour of stored history goes before the live points (once: only what is
    /// older than the first live point and inside the hour).
    fn seed_live(&mut self, samples: &[UpsSample]) {
        let first = self.live.first().map(|l| l.0).unwrap_or(i64::MAX);
        // Half an hour more than the hour: the sample before the window lets the line start
        // at the chart's left edge.
        let since = now_secs() - LIVE_SECS - 1800;
        let mut older: Vec<Live> = samples
            .iter()
            .filter(|s| s.ts < first && s.ts >= since && !s.status.split_whitespace().any(|w| w == "OFF"))
            .map(|s| (s.ts, s.load, s.charge, s.input_voltage))
            .collect();
        if older.is_empty() {
            return;
        }
        older.append(&mut self.live);
        self.live = older;
    }

    fn fill(&mut self, c: &UpsConfig) {
        use UpsField::*;
        let password_set = self.status().is_some_and(|s| s.password_set);
        let f = &mut self.form;
        f.set(Host, &c.host, 120, ti::any_char, false);
        f.set(Port, &c.port.to_string(), 5, digits, false);
        f.set(Name, &c.ups_name, 64, ti::any_char, false);
        let user = if c.username.is_empty() {
            QNAP_USER
        } else {
            c.username.as_str()
        };
        f.set(User, user, 64, ti::any_char, false);
        f.set(Password, "", 128, ti::any_char, true);
        f.set(Poll, &c.poll_secs.to_string(), 2, digits, false);
        f.set(Battery, &c.shutdown.battery_percent.to_string(), 3, digits, false);
        f.set(Runtime, &c.shutdown.runtime_secs.to_string(), 5, digits, false);
        f.set(Delay, &c.shutdown.delay_secs.to_string(), 4, digits, false);
        f.set(TestDays, &c.self_test.every_days.to_string(), 2, digits, false);
        f.set(
            TestAt,
            &hhmm(c.self_test.at_minute),
            5,
            |ch| ch.is_ascii_digit() || ch == ':',
            false,
        );
        for (field, d) in [
            (Port, "3493"),
            (Name, "qnapups"),
            (User, QNAP_USER),
            (Password, QNAP_PASSWORD),
            (Poll, "2"),
            (Battery, "30"),
            (Runtime, "120"),
            (Delay, "60"),
            (TestDays, "14"),
            (TestAt, "03:00"),
        ] {
            f.set_default(field, d);
        }
        // No password stored yet: start with QNAP's.
        if !password_set {
            f.refresh(Password, QNAP_PASSWORD);
        }
        self.enabled = c.enabled;
        self.shutdown_on = c.shutdown.enabled;
        self.action = c.shutdown.action;
        self.test_on = c.self_test.enabled;
        self.test_deep = c.self_test.deep;
    }

    /// Server or port in the boxes differ from the saved ones: the stored password does not
    /// go with them (the service deletes it), so it must be entered again.
    fn server_changed(&self) -> bool {
        self.editing == Some(Sect::Conn)
            && self.view.as_ref().is_some_and(|v| {
                !v.config
                    .host
                    .trim()
                    .eq_ignore_ascii_case(self.form.text(UpsField::Host).trim())
                    || self.form.text(UpsField::Port).trim().parse::<u16>().ok() != Some(v.config.port)
            })
    }

    /// A stored password usable for the server in the boxes.
    fn password_stored(&self) -> bool {
        !self.server_changed() && self.status().is_some_and(|s| s.password_set)
    }

    /// Saves `c` (UAC); the password goes along when one is typed.
    fn save(&mut self, c: UpsConfig) {
        if self.busy {
            return;
        }
        let pw = self.form.text(UpsField::Password);
        if c.enabled && pw.is_empty() && self.server_changed() {
            self.result = Some(Err(tr(self.lang, "請輸入密碼", "Enter a password").into()));
            return;
        }
        self.busy = true;
        self.result = None;
        self.cmds.push(UiCommand::ApplyConfig(Box::new(ConfigChange::Ups {
            ups: c,
            password: (!pw.is_empty()).then_some(Some(pw)),
        })));
    }

    /// A switch in a card header: saved right away (like Windows settings).
    fn toggle_saved(&mut self, f: impl FnOnce(&mut UpsConfig)) {
        let Some(mut c) = self.view.as_ref().map(|v| v.config.clone()) else {
            return;
        };
        f(&mut c);
        match c.issue() {
            // Monitoring on but no server yet: open the card to fill it in.
            Some(_) => {
                self.fill(&c);
                self.editing = Some(Sect::Conn);
            }
            None => {
                self.enabled = c.enabled;
                self.shutdown_on = c.shutdown.enabled;
                self.test_on = c.self_test.enabled;
                self.save(c);
            }
        }
    }

    /// The configuration the page shows now.
    fn current(&self) -> Result<UpsConfig, String> {
        use UpsField::*;
        let l = self.lang;
        let t = |f| self.form.text(f).trim().to_string();
        let n = |f, what: &str| -> Result<u32, String> {
            t(f).parse::<u32>()
                .map_err(|_| format!("{what}{}", tr(l, "需為數字", " must be a number")))
        };
        let c = UpsConfig {
            enabled: self.enabled,
            host: t(Host),
            port: t(Port).parse().unwrap_or(0),
            ups_name: t(Name),
            username: t(User),
            poll_secs: n(Poll, tr(l, "輪詢間隔", "Poll interval"))?,
            shutdown: ShutdownPolicy {
                enabled: self.shutdown_on,
                battery_percent: n(Battery, tr(l, "電量門檻", "Battery threshold"))?,
                runtime_secs: n(Runtime, tr(l, "剩餘時間門檻", "Runtime threshold"))?,
                action: self.action,
                delay_secs: n(Delay, tr(l, "倒數", "Countdown"))?,
                // Set on the network protection page; kept as saved.
                trust_fsd: self.view.as_ref().map(|v| v.config.shutdown.trust_fsd).unwrap_or(false),
            },
            self_test: nlm_core::ups::SelfTestSchedule {
                enabled: self.test_on,
                every_days: n(TestDays, tr(l, "測試間隔", "Test interval"))?,
                at_minute: parse_hhmm(&t(TestAt))
                    .ok_or_else(|| tr(l, "時間格式為 HH:MM", "Times are HH:MM").to_string())?,
                deep: self.test_deep,
            },
        };
        match c.issue() {
            Some(e) => Err(e.into()),
            None => Ok(c),
        }
    }

    /// A card is open for editing (its boxes are kept when the service pushes the settings).
    fn dirty(&self) -> bool {
        self.editing.is_some()
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Ups(v) => {
                let keep = self.dirty() && self.view.as_ref().is_some_and(|o| o.config == v.config);
                if !keep {
                    self.fill(&v.config);
                }
                self.record(&v.status);
                self.view = Some(*v);
            }
            UiEvent::UpsStatus(st) => {
                self.record(&st);
                if let Some(v) = &mut self.view {
                    v.status = *st;
                }
            }
            UiEvent::UpsHistory(s, st) => {
                self.history = Some((s, st));
                // A new range: the lines drawn now rearrange into the new ones.
                if let Some(from) = self.morph_from.take() {
                    let now = self.form.clock.unwrap_or_else(std::time::Instant::now);
                    self.morph = Some((now, from));
                    self.form.busy_until = Some(now + std::time::Duration::from_millis(crate::form::MORPH_MS));
                }
            }
            UiEvent::UpsRecent(s) => self.seed_live(&s),
            UiEvent::UpsTested(r) => {
                self.working = false;
                self.test = Some(r);
            }
            UiEvent::UpsScanned(r) => {
                self.working = false;
                self.scan = Some(r);
            }
            UiEvent::UpsNames(r) => {
                self.working = false;
                // One UPS on the server: take it.
                if let Ok([one]) = r.as_deref() {
                    self.form.refresh(UpsField::Name, one);
                }
                self.names = Some(r);
            }
            UiEvent::UpsCommands(r) => self.commands = Some(r),
            UiEvent::UpsRan(r) => self.ran = Some(r),
            UiEvent::UpsCalibrationReset(r) => {
                self.busy = false;
                let ok = r.is_ok();
                self.result = Some(r);
                if ok {
                    self.load();
                }
            }
            UiEvent::NetworkApplied(r) if self.busy => {
                self.busy = false;
                if r.is_ok() {
                    self.editing = None;
                    self.form.refresh(UpsField::Password, "");
                }
                self.result = Some(r);
                self.load();
            }
            UiEvent::Error(e) if self.busy => {
                self.busy = false;
                self.result = Some(Err(e));
            }
            _ => {}
        }
    }

    /// Adds a live sample for the trend chart.
    fn record(&mut self, st: &UpsStatus) {
        let (Some(t), Some(v)) = (st.updated_at, st.values.as_ref()) else {
            return;
        };
        if st.link != UpsLink::Connected || self.live.last().is_some_and(|l| l.0 >= t) {
            return;
        }
        self.live.push((t, v.load, v.battery_charge, v.input_voltage));
        // Older than the hour shown, except the last of them (the line starts at the edge).
        let old = self.live.iter().take_while(|l| l.0 < t - LIVE_SECS).count();
        self.live.drain(..old.saturating_sub(1));
        if self.live.len() > LIVE_MAX {
            self.live.drain(..self.live.len() - LIVE_MAX);
        }
    }

    pub fn status(&self) -> Option<&UpsStatus> {
        self.view.as_ref().map(|v| &v.status)
    }

    fn state_label(&self) -> (String, Tone) {
        let l = self.lang;
        let Some(st) = self.status() else {
            return (tr(l, "載入中…", "Loading…").into(), Tone::Muted);
        };
        match &st.link {
            UpsLink::Off => (tr(l, "未啟用", "Off").into(), Tone::Muted),
            UpsLink::Connecting => (tr(l, "連線中…", "Connecting…").into(), Tone::Caution),
            UpsLink::Failed(e) => (format!("{}{e}", tr(l, "無法連線：", "Cannot connect: ")), Tone::Err),
            UpsLink::Connected => {
                let v = st.values.as_ref();
                let flag = |f: &str| v.is_some_and(|v| v.flag(f));
                if flag("LB") {
                    (tr(l, "電池電量低", "Battery low").into(), Tone::Err)
                } else if flag("OB") {
                    (
                        tr(l, "電池供電中（市電中斷）", "On battery (power lost)").into(),
                        Tone::Caution,
                    )
                } else if flag("RB") {
                    (
                        tr(l, "市電供電，需要更換電池", "On line power, replace the battery").into(),
                        Tone::Caution,
                    )
                } else if flag("OL") {
                    (tr(l, "市電供電", "On line power").into(), Tone::Ok)
                } else {
                    (v.map(|v| v.status.clone()).unwrap_or_default(), Tone::Secondary)
                }
            }
        }
    }

    /// WinNUT's metric grid: input / output voltage, load, input / output frequency and power
    /// first; values the UPS does not report give way to temperature, battery age, transfer
    /// range, rated power, self-test result and output current. (title, value, subtitle)
    fn metrics(&self, v: Option<&UpsValues>) -> Vec<(String, String, Option<String>)> {
        let l = self.lang;
        let num = |x: Option<f64>, digits: usize, unit: &str| x.map(|x| format!("{x:.digits$} {unit}"));
        let Some(v) = v else {
            return [
                tr(l, "輸入電壓", "Input voltage"),
                tr(l, "輸出電壓", "Output voltage"),
                tr(l, "負載", "Load"),
                tr(l, "輸入頻率", "Input frequency"),
                tr(l, "輸出頻率", "Output frequency"),
                tr(l, "功率", "Power"),
            ]
            .into_iter()
            .map(|t| (t.to_string(), "—".to_string(), None))
            .collect();
        };
        let lo = v.var_num("input.transfer.low");
        let hi = v.var_num("input.transfer.high");
        let nominal_in = v.var_num("input.voltage.nominal");
        let rated = v.nominal_watts.or(v.var_num("ups.realpower.nominal"));
        let estimated = v.var("ups.realpower").is_none() && v.power_watts.is_some();
        let primary: Vec<(String, Option<String>, Option<String>)> = vec![
            (
                tr(l, "輸入電壓", "Input voltage").into(),
                num(v.input_voltage, 1, "V"),
                match (lo, hi) {
                    (Some(a), Some(b)) => Some(match l {
                        Lang::Zh => format!("轉換範圍 {a:.0}–{b:.0} V"),
                        Lang::En => format!("transfer {a:.0}–{b:.0} V"),
                        Lang::Ja => format!("切替範囲 {a:.0}–{b:.0} V"),
                    }),
                    _ => None,
                },
            ),
            (
                tr(l, "輸出電壓", "Output voltage").into(),
                num(v.output_voltage, 1, "V"),
                None,
            ),
            (tr(l, "負載", "Load").into(), num(v.load, 0, "%"), None),
            (
                tr(l, "輸入頻率", "Input frequency").into(),
                num(v.input_frequency, 1, "Hz"),
                None,
            ),
            (
                tr(l, "輸出頻率", "Output frequency").into(),
                num(v.output_frequency, 1, "Hz"),
                None,
            ),
            (
                tr(l, "功率", "Power").into(),
                num(v.power_watts, 0, "W"),
                (estimated && rated.is_some()).then(|| match l {
                    Lang::Zh => format!("依額定 {:.0} W 估算", rated.unwrap_or_default()),
                    Lang::En => format!("estimated from {:.0} W rated", rated.unwrap_or_default()),
                    Lang::Ja => format!("定格 {:.0} W から推定", rated.unwrap_or_default()),
                }),
            ),
        ];
        let today = {
            let (y, m, d, _, _) = civil(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
                self.utc_offset,
            );
            (y, m, d)
        };
        let age = v.battery_age(today);
        let temp = v
            .temperature
            .or(v.var_num("ups.temperature"))
            .or(v.var_num("battery.temperature"));
        let test = self.self_test_text().or_else(|| {
            v.var("ups.test.result")
                .map(|r| crate::nutnames::value("ups.test.result", r, l))
        });
        let secondary: Vec<(String, Option<String>, Option<String>)> = vec![
            (tr(l, "溫度", "Temperature").into(), num(temp, 1, "°C"), None),
            (
                tr(l, "電池年齡", "Battery age").into(),
                age.as_ref().map(|(y, _)| format!("{y:.1} {}", tr(l, "年", "y"))),
                age.as_ref().map(|(_, d)| format!("{}{d}", tr(l, "日期 ", "date "))),
            ),
            (
                tr(l, "轉換範圍", "Transfer range").into(),
                match (lo, hi) {
                    (Some(a), Some(b)) => Some(format!("{a:.0}–{b:.0} V")),
                    _ => None,
                },
                nominal_in.map(|n| format!("{}{n:.0} V", tr(l, "標稱 ", "nominal "))),
            ),
            (tr(l, "額定功率", "Rated power").into(), num(rated, 0, "W"), None),
            (tr(l, "自我測試", "Self-test").into(), test, None),
            (
                tr(l, "輸出電流", "Output current").into(),
                num(v.output_current, 1, "A"),
                None,
            ),
        ];
        primary
            .into_iter()
            .chain(secondary)
            .filter_map(|(t, val, sub)| val.map(|val| (t, val, sub)))
            .take(6)
            .collect()
    }

    /// The device information card: (label, value).
    /// The event list as chart markers (doc "chart event markers").
    pub fn markers(st: Option<&UpsStatus>) -> Vec<crate::form::Marker> {
        st.map(|s| {
            s.events
                .iter()
                .map(|e| crate::form::Marker {
                    ts: e.ts,
                    tone: match e.level.as_str() {
                        "error" => Tone::Err,
                        "warning" => Tone::Caution,
                        _ => Tone::Secondary,
                    },
                    text: e.text.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
    }

    fn device_rows(&self, v: Option<&UpsValues>) -> Vec<(String, String)> {
        let l = self.lang;
        let Some(v) = v else {
            return vec![(tr(l, "狀態", "State").into(), tr(l, "未連線", "Not connected").into())];
        };
        let driver = match (v.var("driver.name"), v.var("driver.version")) {
            (Some(n), Some(ver)) => Some(format!("{n} {ver}")),
            (Some(n), None) => Some(n.to_string()),
            _ => v.driver.clone(),
        };
        let rated = match (
            v.nominal_watts.or(v.var_num("ups.realpower.nominal")),
            v.var_num("ups.power.nominal"),
        ) {
            (Some(w), Some(va)) => Some(format!("{w:.0} W / {va:.0} VA")),
            (Some(w), None) => Some(format!("{w:.0} W")),
            (None, Some(va)) => Some(format!("{va:.0} VA")),
            _ => None,
        };
        let beeper = v
            .beeper
            .clone()
            .map(|b| crate::nutnames::value("ups.beeper.status", &b, l));
        [
            (tr(l, "製造商", "Manufacturer"), v.manufacturer.clone()),
            (tr(l, "型號", "Model"), v.model.clone()),
            (tr(l, "序號", "Serial"), v.serial.clone()),
            (tr(l, "韌體", "Firmware"), v.firmware.clone()),
            (tr(l, "驅動程式", "Driver"), driver),
            (tr(l, "額定容量", "Rating"), rated),
            (tr(l, "電池類型", "Battery type"), v.battery_type.clone()),
            (
                tr(l, "電池日期", "Battery date"),
                v.var("battery.mfr.date").map(str::to_string),
            ),
            (tr(l, "蜂鳴器", "Beeper"), beeper),
            (tr(l, "上次自我測試", "Last self-test"), self.self_test_text()),
            (tr(l, "狀態代碼", "Status"), Some(v.status.clone())),
        ]
        .into_iter()
        .filter_map(|(k, val)| val.filter(|x| !x.is_empty()).map(|x| (k.to_string(), x)))
        .take(11)
        .collect()
    }

    /// "通過（2026-11-22 14:28）", "測試中…", or None before any result.
    fn self_test_text(&self) -> Option<String> {
        let l = self.lang;
        let st = &self.status()?.self_test;
        if st.running_since.is_some() {
            return Some(tr(l, "測試中…", "Running…").into());
        }
        let at = st.last_at?;
        let word = match st.outcome() {
            "passed" => tr(l, "通過", "Passed"),
            "warning" => tr(l, "警告", "Warning"),
            "error" => tr(l, "失敗", "Failed"),
            "aborted" => tr(l, "已中止", "Aborted"),
            _ => st.last_result.as_str(),
        };
        Some(match l {
            Lang::En => format!("{word} ({})", full_time(at, self.utc_offset)),
            _ => format!("{word}（{}）", full_time(at, self.utc_offset)),
        })
    }

    fn action_label(l: Lang, a: StopAction) -> &'static str {
        match a {
            StopAction::Shutdown => tr(l, "關機", "Shut down"),
            StopAction::Hibernate => tr(l, "休眠", "Hibernate"),
            StopAction::Sleep => tr(l, "睡眠", "Sleep"),
        }
    }
}

impl FormPage for UpsPage {
    type H = UpsHit;
    type F = UpsField;

    fn form(&self) -> &Form<UpsField> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<UpsField> {
        &mut self.form
    }

    fn order(&self) -> Vec<UpsField> {
        use UpsField::*;
        vec![Host, Port, Name, User, Password, Poll, Battery, Runtime, Delay]
    }

    /// Dragging the event list's scroll bar moves the list (the thumb follows the pointer);
    /// everything else as on any page.
    fn page_drag(
        &mut self,
        pressed: crate::form::Hit<UpsHit, UpsField>,
        x: i32,
        y: i32,
        panel: Rect,
        dpi: u32,
        m: &dyn Measure,
    ) -> bool {
        if let Some(els) = self.modal(panel, dpi, m) {
            return match pressed {
                crate::form::Hit::Input(f) => self.form.drag(&els, f, x, dpi, m),
                _ => false,
            };
        }
        let (els, h) = self.build(panel, dpi, m);
        match pressed {
            // Dragging across a history chart marks the period to zoom to.
            crate::form::Hit::Do(UpsHit::Zoom) => {
                let Some((cx, cw, ..)) = self.chart_at.get() else {
                    return false;
                };
                let start = self.select.map(|s| s.0).or(self.form.mouse.map(|m| m.0)).unwrap_or(x);
                let now = x.clamp(cx, cx + cw);
                let before = self.select;
                self.select = Some((start.clamp(cx, cx + cw), now));
                self.select != before
            }
            crate::form::Hit::Do(UpsHit::EventsBar) => {
                let Some((list, max)) = self.events_view.get() else {
                    return false;
                };
                let total = max + list.h;
                let thumb = (list.h * list.h / total.max(1)).max(scale(24, dpi));
                let travel = (list.h - thumb).max(1);
                let at = y + self.form.scroll - list.y - thumb / 2;
                let before = self.events_scroll;
                self.events_scroll = (at.clamp(0, travel) as i64 * max as i64 / travel as i64) as i32;
                self.events_scroll != before
            }
            crate::form::Hit::Scrollbar => self.form.scroll_drag(y, panel, dpi, h),
            crate::form::Hit::Input(f) => self.form.drag(&els, f, x, dpi, m),
            _ => false,
        }
    }

    /// Over the expanded event list the wheel scrolls the list, not the page.
    fn page_wheel(&mut self, delta: i32, panel: Rect, dpi: u32, m: &dyn Measure) -> bool {
        if self.modal(panel, dpi, m).is_some() {
            return false;
        }
        let (_, h) = self.build(panel, dpi, m);
        if let (Some((list, max)), Some((mx, my))) = (self.events_view.get(), self.form.mouse) {
            if list.contains(mx, my + self.form.scroll) && max > 0 {
                let before = self.events_scroll.clamp(0, max);
                self.events_scroll = (before - delta * scale(48, dpi) / 120).clamp(0, max);
                if self.events_scroll != before {
                    return true;
                }
                // At either end the page scrolls on.
            }
        }
        self.form.wheel(delta, panel, dpi, h)
    }

    fn page_release(&mut self) {
        self.form.grab = None;
        self.zoom_to_selection();
    }

    fn placeholder(&self, f: UpsField, ph: &'static str) -> &'static str {
        if f == UpsField::Password && self.password_stored() {
            tr(self.lang, "（不變更）", "(unchanged)")
        } else {
            ph
        }
    }

    fn click(&mut self, h: UpsHit) {
        match h {
            UpsHit::CancelShutdown => self.cmds.push(UiCommand::CancelShutdown),
            UpsHit::RangeMenu(i) => self.menu = if self.menu == Some(i) { None } else { Some(i) },
            UpsHit::EventsBar => {}
            UpsHit::ToggleEvents => {
                self.events_all = !self.events_all;
                self.events_scroll = 0;
            }
            UpsHit::ToggleCmds => {
                self.cmds_open = !self.cmds_open;
                if self.cmds_open && self.commands.is_none() {
                    self.cmds.push(UiCommand::UpsCommands);
                }
            }
            // Zooming is a drag (`page_drag`, `page_release`), not a click.
            UpsHit::Zoom => {}
            UpsHit::ResetCalibration => {
                if !self.busy {
                    self.busy = true;
                    self.result = None;
                    self.cmds.push(UiCommand::ResetUpsCalibration);
                }
            }
            UpsHit::Range(i) => {
                self.menu = None;
                // Rearranging applies to a range change, not to zooming (Tor ui-design §5.5).
                if self.zoom.is_none() && i != self.range {
                    self.morph_from = Some(self.shown.borrow().clone());
                }
                self.zoom = None;
                self.range = i;
                self.cmds.push(UiCommand::LoadUps(RANGES[i]));
            }
            UpsHit::Run(i) => {
                if let Some(Ok(list)) = &self.commands {
                    if let Some(c) = list.get(i).cloned() {
                        let (_, danger) = crate::nutnames::command(&c, self.lang);
                        if danger && self.confirm != Some(i) {
                            self.confirm = Some(i);
                            return;
                        }
                        self.confirm = None;
                        self.ran = None;
                        self.cmds.push(UiCommand::UpsRun(c));
                    }
                }
            }
            UpsHit::Enabled => self.toggle_saved(|c| c.enabled = !c.enabled),
            UpsHit::ShutdownOn => self.toggle_saved(|c| c.shutdown.enabled = !c.shutdown.enabled),
            UpsHit::SelfTestOn => self.toggle_saved(|c| c.self_test.enabled = !c.self_test.enabled),
            UpsHit::TestKind(deep) => self.test_deep = deep,
            UpsHit::Edit(sect) => {
                if let Some(v) = self.view.clone() {
                    self.fill(&v.config);
                }
                self.result = None;
                self.test = None;
                self.names = None;
                self.editing = Some(sect);
            }
            UpsHit::FindNames => {
                let t = |f| self.form.text(f).trim().to_string();
                if t(UpsField::Host).is_empty() {
                    self.names = Some(Err(
                        tr(self.lang, "請先填入 NUT 伺服器", "Enter the NUT server first").into()
                    ));
                    return;
                }
                let pw = self.form.text(UpsField::Password);
                self.working = true;
                self.names = None;
                self.cmds.push(UiCommand::UpsTest {
                    host: t(UpsField::Host),
                    port: t(UpsField::Port).parse().unwrap_or(3493),
                    ups: String::new(),
                    username: t(UpsField::User),
                    password: (!pw.is_empty()).then_some(pw),
                    names_only: true,
                });
            }
            UpsHit::UseName(i) => {
                if let Some(n) = self
                    .names
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .and_then(|l| l.get(i))
                    .cloned()
                {
                    self.form.refresh(UpsField::Name, &n);
                }
            }
            UpsHit::Action(a) => self.action = a,
            UpsHit::Test => {
                let t = |f| self.form.text(f).trim().to_string();
                let pw = self.form.text(UpsField::Password);
                if t(UpsField::Host).is_empty() {
                    self.test = Some(Err(tr(
                        self.lang,
                        "請先填入 NUT 伺服器位址（直連時通常是 NAS，可按「使用直連 NAS」）",
                        "Enter the NUT server address first (on a direct link usually the NAS: \"Use the direct-link NAS\")",
                    )
                    .into()));
                    return;
                }
                self.working = true;
                self.test = None;
                self.cmds.push(UiCommand::UpsTest {
                    host: t(UpsField::Host),
                    port: t(UpsField::Port).parse().unwrap_or(3493),
                    ups: t(UpsField::Name),
                    username: t(UpsField::User),
                    password: (!pw.is_empty()).then_some(pw),
                    names_only: false,
                });
            }
            UpsHit::Scan => {
                let host = self.form.text(UpsField::Host);
                let from_host = host
                    .rsplit_once('.')
                    .map(|x| x.0.to_string())
                    .filter(|p| p.split('.').count() == 3);
                let prefix = from_host.unwrap_or_else(|| {
                    let h = self
                        .view
                        .as_ref()
                        .map(|v| v.host.octets())
                        .unwrap_or([192, 168, 137, 1]);
                    format!("{}.{}.{}", h[0], h[1], h[2])
                });
                self.working = true;
                self.scan = None;
                self.scan_prefix = prefix.clone();
                self.cmds.push(UiCommand::UpsScan(prefix));
            }
            UpsHit::UseDirect => {
                if let Some(r) = self.view.as_ref().and_then(|v| v.reservations.first()) {
                    let ip = r.ip.to_string();
                    self.form.refresh(UpsField::Host, &ip);
                    // QNAP's NUT server calls its UPS "qnapups".
                    if self.form.text(UpsField::Name).trim().is_empty()
                        || self.form.text(UpsField::Name).trim() == "ups"
                    {
                        self.form.refresh(UpsField::Name, "qnapups");
                    }
                }
            }
            UpsHit::UseHost(i) => {
                if let Some(Ok(list)) = &self.scan {
                    if let Some(h) = list.get(i).cloned() {
                        self.form.refresh(UpsField::Host, &h);
                    }
                }
            }
            UpsHit::Save => match self.current() {
                Ok(c) => self.save(c),
                Err(e) => self.result = Some(Err(e)),
            },
            UpsHit::Cancel => {
                if let Some(v) = self.view.clone() {
                    self.fill(&v.config);
                }
                self.editing = None;
                self.result = None;
            }
        }
    }

    fn modal(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<UpsHit, UpsField>>> {
        self.edit_dialog(panel, dpi, ms)
    }

    fn close_menus(&mut self) {
        self.menu = None;
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<UpsHit, UpsField>>, i32) {
        if self.settings_mode {
            return self.build_settings(panel, dpi, ms);
        }
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let gap = s(m::CARD_GAP).max(s(12));
        let on = self.connected && self.view.is_some();
        let mut v: Vec<El<UpsHit, UpsField>> = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let st = self.status();
        let connected = st.is_some_and(|s| s.link == UpsLink::Connected);
        let vals = st.and_then(|s| s.values.clone()).filter(|_| connected);

        // ---- countdown
        if let Some(c) = st.and_then(|s| s.countdown) {
            let card = Rect::new(x, y, cw, s(64));
            v.push(El::Card(card));
            let text = match l {
                Lang::Zh => format!(
                    "UPS 電量不足：{} 秒後{}",
                    c.remaining_secs,
                    Self::action_label(l, c.action)
                ),
                Lang::En => format!(
                    "UPS battery low: {} in {} s",
                    Self::action_label(l, c.action),
                    c.remaining_secs
                ),
                Lang::Ja => format!(
                    "UPS 残量低下：{} 秒後に{}",
                    c.remaining_secs,
                    Self::action_label(l, c.action)
                ),
            };
            v.push(El::Text(
                Rect::new(card.x + pad, card.y + s(20), cw - s(200), s(24)),
                text,
                Font::CardTitle,
                Tone::Err,
            ));
            let label = tr(l, "取消關機", "Cancel");
            let w = bw(ms, label, dpi);
            v.push(El::Button(
                Rect::new(card.right() - pad - w, card.y + s(16), w, s(32)),
                UpsHit::CancelShutdown,
                label.into(),
                true,
                on,
            ));
            y = card.bottom() + s(8);
        } else if st.is_some_and(|s| s.cancelled) {
            v.push(El::Text(
                Rect::new(x, y, cw, s(20)),
                tr(
                    l,
                    "已取消自動關機：電力恢復前不會再倒數。",
                    "Shutdown cancelled: no countdown until the power is back.",
                )
                .into(),
                Font::Caption,
                Tone::Caution,
            ));
            y += s(26);
        }

        // ---- dashboard: battery ring | metric grid
        let h = s(250);
        let bw_ = (cw / 3).clamp(s(230), s(300));
        let bat = Rect::new(x, y, bw_, h);
        v.push(El::Card(bat));
        let (state, tone) = self.state_label();
        v.push(El::Text(
            Rect::new(bat.x + pad, bat.y + s(12), bat.w - 2 * pad, s(22)),
            state,
            Font::BodyStrong,
            tone,
        ));
        let charge = vals.as_ref().and_then(|v| v.battery_charge);
        let ring_tone = match &vals {
            Some(v) if v.flag("LB") || charge.is_some_and(|c| c < 30.0) => Tone::Err,
            Some(v) if v.flag("OB") => Tone::Caution,
            Some(_) => Tone::Ok,
            None => Tone::Muted,
        };
        let (rcx, rcy) = (bat.x + bat.w / 2, bat.y + s(100));
        donut(
            &mut v,
            rcx as f32,
            rcy as f32,
            s(54) as f32,
            s(14) as f32,
            &[(charge.unwrap_or(0.0) / 100.0, ring_tone)],
        );
        v.push(El::Center(
            Rect::new(rcx - s(50), rcy - s(20), s(100), s(36)),
            charge.map(|c| format!("{c:.0}%")).unwrap_or_else(|| "—".into()),
            Font::Hero,
            Tone::Primary,
        ));
        v.push(El::Center(
            Rect::new(bat.x, rcy + s(18), bat.w, s(18)),
            tr(l, "電量", "Charge").into(),
            Font::Caption,
            Tone::Secondary,
        ));
        let shown = vals.as_ref().and_then(UpsValues::runtime);
        let runtime = shown
            .map(|(r, _)| duration(l, r.max(0.0) as u64))
            .unwrap_or_else(|| "—".into());
        // Learned from real discharges (shorter than the UPS's own estimate).
        let runtime_label = if shown.is_some_and(|(_, learned)| learned) {
            tr(l, "剩餘時間（已校正）", "Runtime (calibrated)")
        } else {
            tr(l, "剩餘時間", "Runtime")
        };
        let bvolt = vals
            .as_ref()
            .and_then(|v| v.battery_voltage)
            .map(|b| format!("{b:.1} V"))
            .unwrap_or_else(|| "—".into());
        let half = (bat.w - 2 * pad) / 2;
        for (i, (k, val)) in [(runtime_label, runtime), (tr(l, "電池電壓", "Battery"), bvolt)]
            .into_iter()
            .enumerate()
        {
            let cx = bat.x + pad + i as i32 * half;
            v.push(El::Center(
                Rect::new(cx, bat.y + s(166), half, s(18)),
                k.into(),
                Font::Caption,
                Tone::Secondary,
            ));
            v.push(El::Center(
                Rect::new(cx, bat.y + s(184), half, s(22)),
                val,
                Font::BodyStrong,
                Tone::Primary,
            ));
        }
        // WinNUT's power-state indicators.
        let flags = [
            ("OL", tr(l, "市電", "Line"), Tone::Ok),
            ("OB", tr(l, "電池", "Battery"), Tone::Caution),
            ("LB", tr(l, "電量低", "Low"), Tone::Err),
            ("OVER", tr(l, "過載", "Overload"), Tone::Err),
        ];
        let pw = (bat.w - 2 * pad - s(18)) / 4;
        for (i, (f, label, t)) in flags.iter().enumerate() {
            let r = Rect::new(bat.x + pad + i as i32 * (pw + s(6)), bat.y + s(216), pw, s(22));
            let lit = vals.as_ref().is_some_and(|v| v.flag(f));
            v.push(El::Fill(
                r,
                if lit { *t } else { Tone::Muted },
                if lit { 0.9 } else { 0.18 },
            ));
            v.push(El::Center(
                r,
                (*label).into(),
                Font::Caption,
                if lit { Tone::Primary } else { Tone::Muted },
            ));
        }

        let grid = Rect::new(bat.right() + gap, y, cw - bw_ - gap, h);
        v.push(El::Card(grid));
        let mets = self.metrics(vals.as_ref());
        let (cols, rows) = (3, 2);
        let cellw = (grid.w - 2 * pad) / cols;
        let cellh = (grid.h - s(24)) / rows;
        for (i, (title, value, sub)) in mets.into_iter().enumerate().take((cols * rows) as usize) {
            let cx = grid.x + pad + (i as i32 % cols) * cellw;
            let cy = grid.y + s(16) + (i as i32 / cols) * cellh;
            v.push(El::Text(
                Rect::new(cx, cy, cellw - s(8), s(18)),
                title,
                Font::Caption,
                Tone::Secondary,
            ));
            v.push(El::Text(
                Rect::new(cx, cy + s(22), cellw - s(8), s(36)),
                value,
                Font::Hero,
                Tone::Primary,
            ));
            if let Some(sub) = sub {
                v.push(El::Text(
                    Rect::new(cx, cy + s(62), cellw - s(8), s(18)),
                    sub,
                    Font::Caption,
                    Tone::Muted,
                ));
            }
        }
        y = bat.bottom() + gap;

        // ---- live trend
        let card = Rect::new(x, y, cw, s(180));
        v.push(El::Card(card));
        v.push(El::Text(
            Rect::new(card.x + pad, card.y + s(10), cw - 2 * pad, s(20)),
            tr(l, "即時趨勢", "Live trend").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        crate::form::legend(
            &mut v,
            card.right() - pad,
            card.y + s(10),
            &[
                (tr(l, "電量", "Charge"), Tone::Accent, false),
                (tr(l, "負載", "Load"), Tone::Secondary, false),
            ],
            true,
            dpi,
            ms,
        );
        let area = Rect::new(card.x + pad, card.y + s(40), cw - 2 * pad, s(124));
        if self.live.len() >= 2 {
            // A rolling hour (the stored history fills the part before the page opened).
            let t1 = self.live.last().map(|l| l.0).unwrap_or(0);
            let t0 = t1 - LIVE_SECS;
            let pick = |f: fn(&Live) -> Option<f64>| -> Vec<(i64, f64)> {
                self.live.iter().filter_map(|p| f(p).map(|v| (p.0, v))).collect()
            };
            let off = self.utc_offset;
            let clock = move |ts: i64| {
                let (_, _, _, h, mi) = civil(ts, off);
                format!("{h:02}:{mi:02}:{:02}", (ts + off).rem_euclid(60))
            };
            let markers = Self::markers(st);
            let marks = event_markers(&mut v, area, dpi, s(34), t0, t1, &markers, &clock);
            time_chart(
                &mut v,
                area,
                dpi,
                s(34),
                t0,
                t1,
                0.0,
                100.0,
                &[(0.0, "0".into()), (50.0, "50".into()), (100.0, "100".into())],
                &[],
                &[
                    Series {
                        points: pick(|p| p.2),
                        tone: Tone::Accent,
                        width: s(2) as f32,
                        gap_zero: false,
                    },
                    Series {
                        points: pick(|p| p.1),
                        tone: Tone::Secondary,
                        width: s(2) as f32,
                        gap_zero: true,
                    },
                ],
            );
            event_icons(&mut v, area, dpi, s(34), t0, t1, &markers);
            let (charge, load, input) = (pick(|p| p.2), pick(|p| p.1), pick(|p| p.3));
            v.push(El::Probe(Box::new(
                chart_probe(
                    area,
                    s(34),
                    t0,
                    t1,
                    0.0,
                    100.0,
                    &[
                        (tr(l, "電量", "Charge"), " %", &charge, Tone::Accent),
                        (tr(l, "負載", "Load"), " %", &load, Tone::Secondary),
                        (tr(l, "輸入電壓", "Input"), " V", &input, Tone::Muted),
                    ],
                    &clock,
                )
                .with_markers(marks),
            )));
        } else {
            v.push(El::Center(
                area,
                tr(l, "連線後開始記錄。", "Starts once connected.").into(),
                Font::Caption,
                Tone::Muted,
            ));
        }
        y = card.bottom() + gap;

        // ---- events | device: two lines per event (level and time, then what happened),
        // newest first, like WinNUT; the latest few, or all of them.
        let colw = (cw - gap) / 2;
        let events = st.map(|s| s.events.clone()).unwrap_or_default();
        const SHOWN: usize = 6;
        // Expanded: this many rows tall, the rest scrolls inside the card.
        const VISIBLE: usize = 10;
        let shown = if self.events_all {
            events.len().min(VISIBLE)
        } else {
            events.len().min(SHOWN)
        };
        let more = events.len() > SHOWN;
        let rows = self.device_rows(vals.as_ref());
        let ev_h = s(52) + (shown.max(1) as i32) * s(44) + if more { s(44) } else { s(8) };
        let dev_h = s(52) + rows.len() as i32 * s(22) + s(10);
        let eh = ev_h.max(if self.events_all { 0 } else { dev_h }).max(s(200));
        let ev = Rect::new(x, y, colw, eh);
        v.push(El::Card(ev));
        v.push(El::Text(
            Rect::new(ev.x + pad, ev.y + s(12), ev.w - 2 * pad, s(20)),
            tr(l, "事件紀錄", "Events").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        if !events.is_empty() {
            v.push(El::Right(
                Rect::new(ev.x + pad, ev.y + s(12), ev.w - 2 * pad, s(20)),
                format!("{} {}", events.len(), tr(l, "筆", "entries")),
                Font::Caption,
                Tone::Muted,
            ));
        }
        seam(&mut v, ev.x, ev.y + s(44), ev.w, dpi);
        if events.is_empty() {
            v.push(El::Text(
                Rect::new(ev.x + pad, ev.y + s(56), ev.w - 2 * pad, s(20)),
                tr(l, "目前沒有事件。", "No events yet.").into(),
                Font::Caption,
                Tone::Muted,
            ));
        }
        let today = civil(now_secs(), self.utc_offset);
        // The list: all of it when expanded, scrolled inside its own area.
        let list = Rect::new(ev.x, ev.y + s(48), ev.w, shown as i32 * s(44) + s(4));
        let total = events.len() as i32 * s(44) + s(4);
        let (scroll, take) = if self.events_all {
            let max = (total - list.h).max(0);
            self.events_view.set(Some((list, max)));
            (self.events_scroll.clamp(0, max), events.len())
        } else {
            self.events_view.set(None);
            (0, shown)
        };
        if self.events_all {
            v.push(El::Clip(Some(list)));
        }
        let mut ey = ev.y + s(52) - scroll;
        for e in events.iter().rev().take(take) {
            if ey + s(44) < list.y || ey > list.bottom() {
                ey += s(44);
                continue;
            }
            let (yy, mo, d, h, mi) = civil(e.ts, self.utc_offset);
            let sec = (e.ts + self.utc_offset).rem_euclid(60);
            let (tone, level) = match e.level.as_str() {
                "error" => (Tone::Err, tr(l, "錯誤", "Error")),
                "warning" => (Tone::Caution, tr(l, "警告", "Warning")),
                _ => (Tone::Accent, tr(l, "資訊", "Info")),
            };
            let when = if (yy, mo, d) == (today.0, today.1, today.2) {
                format!("{h:02}:{mi:02}:{sec:02}")
            } else {
                format!("{mo:02}-{d:02} {h:02}:{mi:02}:{sec:02}")
            };
            v.push(El::Text(
                Rect::new(ev.x + pad, ey, s(80), s(18)),
                level.into(),
                Font::Caption,
                tone,
            ));
            v.push(El::Right(
                Rect::new(ev.x + pad, ey, ev.w - 2 * pad, s(18)),
                when,
                Font::Caption,
                Tone::Muted,
            ));
            v.push(El::Text(
                Rect::new(ev.x + pad, ey + s(18), ev.w - 2 * pad, s(20)),
                e.text.clone(),
                Font::Body,
                if tone == Tone::Accent { Tone::Primary } else { tone },
            ));
            ey += s(44);
        }
        if self.events_all {
            v.push(El::Clip(None));
            // The list's own scroll bar.
            if total > list.h {
                let thumb = (list.h * list.h / total).max(s(24));
                let max = total - list.h;
                let ty = list.y + (list.h - thumb) * scroll / max.max(1);
                // A wide grab area over the thin bar; dragging scrolls the list.
                v.push(El::Row(
                    Rect::new(list.right() - s(14), list.y, s(14), list.h),
                    UpsHit::EventsBar,
                    true,
                ));
                v.push(El::Fill(
                    Rect::new(list.right() - s(7), list.y, s(3), list.h),
                    Tone::Muted,
                    0.25,
                ));
                v.push(El::Fill(
                    Rect::new(list.right() - s(7), ty, s(3), thumb),
                    Tone::Secondary,
                    0.9,
                ));
            }
        }
        if more {
            let r = Rect::new(ev.x + s(4), ev.bottom() - s(42), ev.w - s(8), s(36));
            v.push(El::Row(r, UpsHit::ToggleEvents, true));
            v.push(El::Text(
                Rect::new(r.x + pad - s(4), r.y + s(8), r.w - 2 * pad, s(20)),
                if self.events_all {
                    tr(l, "只顯示最近幾筆", "Show the latest only").to_string()
                } else {
                    format!("{}（{}）", tr(l, "顯示全部", "Show all"), events.len())
                },
                Font::Body,
                Tone::Accent,
            ));
            v.push(El::Chevron(
                Rect::new(r.right() - pad - s(18), r.y + s(7), s(22), s(22)),
                "events".into(),
                self.events_all,
            ));
        }
        let dev = Rect::new(
            x + colw + gap,
            y,
            cw - colw - gap,
            if self.events_all { dev_h.max(s(200)) } else { eh },
        );
        v.push(El::Card(dev));
        v.push(El::Text(
            Rect::new(dev.x + pad, dev.y + s(12), dev.w - 2 * pad, s(20)),
            tr(l, "裝置資訊", "Device").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        seam(&mut v, dev.x, dev.y + s(44), dev.w, dpi);
        let mut dy = dev.y + s(52);
        for (k, val) in rows {
            v.push(El::Text(
                Rect::new(dev.x + pad, dy, s(110), s(20)),
                k,
                Font::Caption,
                Tone::Secondary,
            ));
            v.push(El::Text(
                Rect::new(dev.x + pad + s(110), dy, dev.w - 2 * pad - s(110), s(20)),
                val,
                Font::Caption,
                Tone::Primary,
            ));
            dy += s(22);
        }
        y = ev.bottom().max(dev.bottom()) + gap;

        // ---- history
        v.push(El::Text(
            Rect::new(x, y, cw, s(22)),
            tr(l, "歷史記錄", "History").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        let names = [
            tr(l, "1 小時", "1 h"),
            tr(l, "6 小時", "6 h"),
            tr(l, "24 小時", "24 h"),
            tr(l, "7 天", "7 d"),
            tr(l, "30 天", "30 d"),
            tr(l, "1 年", "1 y"),
        ];
        let mut menu: Option<El<UpsHit, UpsField>> = None;
        y += s(34);
        let (samples, stats) = match &self.history {
            Some((a, b)) => (a.as_slice(), b.clone()),
            None => (&[][..], UpsStats::default()),
        };
        // Statistics cards.
        let f = |x: Option<f64>, u: &str| x.map(|v| format!("{v:.0}{u}")).unwrap_or_else(|| "—".into());
        let cards = [
            (
                tr(l, "平均輸入電壓", "Avg input"),
                f(stats.avg_input_voltage, " V"),
                format!(
                    "{} {} / {} {}",
                    tr(l, "最低", "min"),
                    f(stats.min_input_voltage, " V"),
                    tr(l, "最高", "max"),
                    f(stats.max_input_voltage, " V")
                ),
            ),
            (
                tr(l, "最大負載", "Max load"),
                f(stats.max_load, " %"),
                format!("{} {}", tr(l, "平均", "avg"), f(stats.avg_load, " %")),
            ),
            (
                tr(l, "最低電量", "Min charge"),
                f(stats.min_charge, " %"),
                format!("{} {}", tr(l, "平均", "avg"), f(stats.avg_charge, " %")),
            ),
            (
                tr(l, "停電次數", "Outages"),
                stats.outages.to_string(),
                format!(
                    "{} {}",
                    tr(l, "電池供電", "on battery"),
                    duration(l, stats.on_battery_secs)
                ),
            ),
        ];
        let sw = (cw - 3 * s(10)) / 4;
        for (i, (k, val, sub)) in cards.into_iter().enumerate() {
            let r = Rect::new(x + i as i32 * (sw + s(10)), y, sw, s(92));
            v.push(El::Card(r));
            v.push(El::Text(
                Rect::new(r.x + pad, r.y + s(10), r.w - 2 * pad, s(18)),
                k.into(),
                Font::Caption,
                Tone::Secondary,
            ));
            v.push(El::Text(
                Rect::new(r.x + pad, r.y + s(30), r.w - 2 * pad, s(32)),
                val,
                Font::Section,
                Tone::Primary,
            ));
            v.push(El::Text(
                Rect::new(r.x + pad, r.y + s(64), r.w - 2 * pad, s(18)),
                sub,
                Font::Caption,
                Tone::Muted,
            ));
        }
        y += s(92) + gap;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let (t0, t1) = self.zoom.unwrap_or((now - RANGES[self.range] as i64 * 3600, now));
        // Zooming works within the week that keeps every sample.
        let zoomable = t1 - t0 > ZOOM_MIN_SECS && t0 >= now - ZOOM_DAYS * 86_400 - 3600;
        self.chart_at.set(None);
        // Not zoomed: the lines run on to "now" with the values the UPS reports now (the
        // history stores a sample only on a change or every 10 minutes).
        let mut with_now: Vec<UpsSample>;
        let samples: &[UpsSample] = match (self.zoom, self.status()) {
            (None, Some(st)) if st.link == UpsLink::Connected && samples.last().is_some_and(|x| x.ts < now) => {
                with_now = samples.to_vec();
                if let Some(v) = &st.values {
                    with_now.push(UpsSample {
                        ts: now,
                        status: v.status.clone(),
                        input_voltage: v.input_voltage,
                        output_voltage: v.output_voltage,
                        load: v.load,
                        charge: v.battery_charge,
                    });
                }
                &with_now
            }
            _ => samples,
        };
        let bands: Vec<(i64, i64, Tone)> = samples
            .windows(2)
            .filter(|w| w[0].status.split_whitespace().any(|f| f == "OB"))
            .map(|w| (w[0].ts, w[1].ts, Tone::Caution))
            .collect();
        let pts = |g: &dyn Fn(&UpsSample) -> Option<f64>| -> Vec<(i64, f64)> {
            samples.iter().filter_map(|x| g(x).map(|v| (x.ts, v))).collect()
        };
        #[allow(clippy::type_complexity)]
        let charts: [(&str, Vec<(&str, Tone, bool)>, Vec<Series>, (f64, f64), &str); 2] = [
            (
                tr(l, "電壓（V）", "Voltage (V)"),
                vec![
                    (tr(l, "輸入", "Input"), Tone::Accent, false),
                    (tr(l, "輸出", "Output"), Tone::Secondary, false),
                ],
                vec![
                    Series {
                        points: pts(&|x| x.input_voltage),
                        tone: Tone::Accent,
                        width: s(2) as f32,
                        gap_zero: false,
                    },
                    Series {
                        points: pts(&|x| x.output_voltage),
                        tone: Tone::Secondary,
                        width: s(2) as f32,
                        gap_zero: false,
                    },
                ],
                bounds(
                    samples
                        .iter()
                        .flat_map(|x| [x.input_voltage, x.output_voltage])
                        .flatten(),
                    10.0,
                    20.0,
                ),
                " V",
            ),
            (
                tr(l, "負載與電量（%）", "Load and charge (%)"),
                vec![
                    (tr(l, "電量", "Charge"), Tone::Accent, false),
                    (tr(l, "負載", "Load"), Tone::Secondary, false),
                    (tr(l, "電池供電", "On battery"), Tone::Caution, true),
                ],
                vec![
                    Series {
                        points: pts(&|x| x.charge),
                        tone: Tone::Accent,
                        width: s(2) as f32,
                        gap_zero: false,
                    },
                    Series {
                        points: pts(&|x| x.load),
                        tone: Tone::Secondary,
                        width: s(2) as f32,
                        gap_zero: true,
                    },
                ],
                (0.0, 100.0),
                " %",
            ),
        ];
        let names_of = [
            [(tr(l, "輸入", "Input"), " V"), (tr(l, "輸出", "Output"), " V")],
            [(tr(l, "電量", "Charge"), " %"), (tr(l, "負載", "Load"), " %")],
        ];
        // One card, two charts on the same time axis; their read-outs move together.
        let ch = s(130);
        let card = Rect::new(x, y, cw, s(52) + 2 * (s(28) + ch + s(10)) + s(24));
        v.push(El::Card(card));
        v.push(El::Text(
            Rect::new(card.x + pad, card.y + s(12), cw - 2 * pad, s(20)),
            tr(l, "電壓、負載與電量", "Voltage, load and charge").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        // The range menu sits above the charts it changes.
        let label = match self.zoom {
            Some(_) => format!("{}{}", tr(l, "範圍：", "Range: "), tr(l, "已放大", "zoomed")),
            None => format!("{}{}", tr(l, "範圍：", "Range: "), names[self.range]),
        };
        let tw = nlm_fluent::flyout::trigger_width(&label, dpi, ms);
        let trig = Rect::new(card.right() - pad - tw, card.y + s(8), tw, s(28));
        v.push(El::Trigger(trig, UpsHit::RangeMenu(0), label, self.menu.is_some()));
        if self.menu.is_some() {
            let fl = nlm_fluent::flyout::Flyout::open(
                trig,
                names.iter().map(|n| n.to_string()).collect(),
                self.range,
                Rect::new(panel.x, 0, panel.w, i32::MAX / 4),
                dpi,
                ms,
                std::time::Instant::now(),
            );
            menu = Some(El::Menu(Box::new(fl), (0..names.len()).map(UpsHit::Range).collect()));
        }
        seam(&mut v, x, card.y + s(44), cw, dpi);
        let mut cy = card.y + s(52);
        // The lines rearranging after a range change: eased progress and the old shapes.
        let morph = self.morph.as_ref().and_then(|(at, from)| {
            let now = self.form.clock.unwrap_or_else(std::time::Instant::now);
            let p = now.saturating_duration_since(*at).as_secs_f32() / (crate::form::MORPH_MS as f32 / 1000.0);
            (p < 1.0).then(|| (nlm_fluent::anim::ease_in_out_cubic(p), from))
        });
        let mut shown: Vec<Vec<(f32, f32)>> = vec![Vec::new(); 4];
        for (ci, (title, legend, series, (lo, hi), unit)) in charts.into_iter().enumerate() {
            v.push(El::Text(
                Rect::new(card.x + pad, cy, cw / 3, s(20)),
                title.into(),
                Font::Caption,
                Tone::Primary,
            ));
            crate::form::legend(&mut v, card.right() - pad, cy, &legend, true, dpi, ms);
            let area = Rect::new(card.x + pad, cy + s(28), cw - 2 * pad, ch);
            if let (Some((e, from)), true) = (morph, samples.len() >= 2) {
                // Rearranging: the axes are the new ones at once; each line goes from its
                // shape on screen to the new one. No markers or read-out until it lands.
                let mid = (lo + hi) / 2.0;
                let label = |x: f64| format!("{x:.0}{}", if x == hi { unit } else { "" });
                time_chart(
                    &mut v,
                    area,
                    dpi,
                    s(44),
                    t0,
                    t1,
                    lo,
                    hi,
                    &[(lo, label(lo)), (mid, label(mid)), (hi, label(hi))],
                    &bands,
                    &[],
                );
                let chart = Rect::new(area.x + s(44), area.y, area.w - s(44), area.h);
                let (w, h) = (chart.w as f32, chart.h as f32);
                for (si, sr) in series.iter().enumerate() {
                    let new = crate::form::line_on_screen(&sr.points, t0, t1, lo, hi);
                    let old = from.get(ci * 2 + si).map(Vec::as_slice).unwrap_or(&[]);
                    let line = crate::form::morph_line(old, &new, e, w, h);
                    if line.len() >= 2 {
                        let px = line
                            .iter()
                            .map(|(fx, fy)| (chart.x as f32 + fx * w, chart.y as f32 + fy * h))
                            .collect();
                        v.push(El::Line(px, sr.width, sr.tone));
                    }
                    shown[ci * 2 + si] = line;
                }
            } else if samples.len() >= 2 {
                let mid = (lo + hi) / 2.0;
                let label = |x: f64| format!("{x:.0}{}", if x == hi { unit } else { "" });
                for (si, sr) in series.iter().enumerate() {
                    shown[ci * 2 + si] = crate::form::line_on_screen(&sr.points, t0, t1, lo, hi);
                }
                let off = self.utc_offset;
                let markers = Self::markers(self.status());
                let marks = event_markers(&mut v, area, dpi, s(44), t0, t1, &markers, &|ts| full_time(ts, off));
                time_chart(
                    &mut v,
                    area,
                    dpi,
                    s(44),
                    t0,
                    t1,
                    lo,
                    hi,
                    &[(lo, label(lo)), (mid, label(mid)), (hi, label(hi))],
                    &bands,
                    &series,
                );
                event_icons(&mut v, area, dpi, s(44), t0, t1, &markers);
                let [(n0, u0), (n1, u1)] = names_of[ci];
                let mut probe = chart_probe(
                    area,
                    s(44),
                    t0,
                    t1,
                    lo,
                    hi,
                    &[
                        (n0, u0, &series[0].points, series[0].tone),
                        (n1, u1, &series[1].points, series[1].tone),
                    ],
                    &|ts| full_time(ts, off),
                )
                .with_markers(marks);
                probe.group = 1;
                if zoomable {
                    let chart = Rect::new(area.x + s(44), area.y, area.w - s(44), area.h);
                    // The period being dragged over.
                    if let Some((a, b)) = self.select {
                        let (l, r) = (a.min(b).max(chart.x), a.max(b).min(chart.right()));
                        if r > l {
                            v.push(El::Fill(Rect::new(l, chart.y, r - l, chart.h), Tone::Accent, 0.22));
                        }
                    }
                    v.push(El::Zone(chart, UpsHit::Zoom));
                    self.chart_at.set(Some((chart.x, chart.w, t0, t1)));
                }
                v.push(El::Probe(Box::new(probe)));
            } else {
                v.push(El::Center(
                    area,
                    tr(l, "這段時間沒有記錄。", "No samples in this range.").into(),
                    Font::Caption,
                    Tone::Muted,
                ));
            }
            cy = area.bottom() + s(10);
        }
        *self.shown.borrow_mut() = shown;
        v.push(El::Text(
            Rect::new(card.x + pad + s(44), card.bottom() - s(28), s(200), s(18)),
            full_time(t0, self.utc_offset),
            Font::Caption,
            Tone::Muted,
        ));
        v.push(El::Right(
            Rect::new(card.right() - pad - s(200), card.bottom() - s(28), s(200), s(18)),
            match self.zoom {
                Some(_) => full_time(t1, self.utc_offset),
                None => tr(l, "現在", "now").into(),
            },
            Font::Caption,
            Tone::Muted,
        ));
        y = card.bottom() + s(10);
        y += gap;
        let _ = on;

        // ---- instant commands: an expander; the commands in groups, power ones in red
        let ci = begin_card(&mut v, x, y, cw);
        let top = y;
        let head = Rect::new(x, y, cw, s(66));
        v.push(El::Row(head, UpsHit::ToggleCmds, on && connected));
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "遠端指令", "Instant commands"),
            Some((
                tr(
                    l,
                    "直接作用在 UPS；紅色的指令會影響輸出（電腦可能斷電），要按兩次。",
                    "Act on the UPS itself; red ones affect its output (the PC may lose power) and need two clicks.",
                )
                .into(),
                Tone::Secondary,
            )),
            dpi,
        );
        v.push(El::Chevron(
            Rect::new(x + cw - pad - s(22), header_mid(top, hy) - s(11), s(22), s(22)),
            "commands".into(),
            self.cmds_open,
        ));
        y = hy;
        fold_begin(&mut v, x, y, cw, "commands", self.cmds_open);
        if self.form.fold_shown("commands", self.cmds_open) {
            match &self.commands {
                None => {
                    y = seam(&mut v, x, y, cw, dpi);
                    v.push(El::Text(
                        Rect::new(x + pad + s(16), y + s(12), cw - 2 * pad, s(20)),
                        tr(l, "載入中…", "Loading…").into(),
                        Font::Caption,
                        Tone::Muted,
                    ));
                    y += s(44);
                }
                Some(Err(e)) => {
                    y = seam(&mut v, x, y, cw, dpi);
                    v.push(El::Text(
                        Rect::new(x + pad + s(16), y + s(12), cw - 2 * pad, s(20)),
                        e.clone(),
                        Font::Caption,
                        Tone::Err,
                    ));
                    y += s(44);
                }
                Some(Ok(list)) if list.is_empty() => {
                    y = seam(&mut v, x, y, cw, dpi);
                    v.push(El::Text(
                        Rect::new(x + pad + s(16), y + s(12), cw - 2 * pad, s(20)),
                        tr(l, "這台 UPS 沒有提供指令。", "This UPS offers no commands.").into(),
                        Font::Caption,
                        Tone::Muted,
                    ));
                    y += s(44);
                }
                Some(Ok(list)) => {
                    let group = |c: &str| -> usize {
                        if c.starts_with("beeper.") {
                            0
                        } else if c.starts_with("test.") || c.starts_with("calibrate.") {
                            1
                        } else if c.starts_with("load.") || c.starts_with("shutdown.") || c.starts_with("bypass.") {
                            2
                        } else {
                            3
                        }
                    };
                    let titles = [
                        tr(l, "蜂鳴器", "Beeper"),
                        tr(l, "電池與測試", "Battery and tests"),
                        tr(l, "輸出與電源", "Output and power"),
                        tr(l, "其他", "Other"),
                    ];
                    let lw = s(150);
                    for (g, gt) in titles.iter().enumerate() {
                        let items: Vec<(usize, &String)> = list
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| group(c) == g)
                            .take(24)
                            .collect();
                        if items.is_empty() {
                            continue;
                        }
                        y = seam(&mut v, x, y, cw, dpi);
                        let row_x = x + pad + s(16);
                        let mut ry = y + s(12);
                        v.push(El::Text(
                            Rect::new(row_x, ry + s(5), lw, s(20)),
                            (*gt).into(),
                            Font::Body,
                            Tone::Secondary,
                        ));
                        let mut bx = row_x + lw;
                        for (i, c) in items {
                            let (name, danger) = crate::nutnames::command(c, l);
                            let label = match (name, self.confirm == Some(i)) {
                                (_, true) => format!("{}{}", tr(l, "確認：", "Confirm: "), name.unwrap_or(c)),
                                (Some(n), false) => n.to_string(),
                                (None, false) => c.clone(),
                            };
                            let w = bw(ms, &label, dpi);
                            if bx + w > x + cw - pad - s(16) && bx > row_x + lw {
                                bx = row_x + lw;
                                ry += s(38);
                            }
                            let r = Rect::new(bx, ry, w, s(30));
                            if danger {
                                v.push(El::Danger(r, UpsHit::Run(i), label, on, self.confirm == Some(i)));
                            } else {
                                v.push(El::Button(r, UpsHit::Run(i), label, false, on));
                            }
                            bx += w + s(8);
                        }
                        y = ry + s(30) + s(12);
                    }
                    let note = match &self.ran {
                        Some(Ok(())) => Some((tr(l, "指令已送出", "Command sent").to_string(), Tone::Ok)),
                        Some(Err(e)) => Some((e.clone(), Tone::Err)),
                        None if self.confirm.is_some() => Some((
                            tr(l, "再按一次紅色按鈕以確認。", "Click the red button again to confirm.").into(),
                            Tone::Caution,
                        )),
                        None => None,
                    };
                    if let Some((t, tone)) = note {
                        y = seam(&mut v, x, y, cw, dpi);
                        v.push(El::Text(
                            Rect::new(x + pad + s(16), y + s(10), cw - 2 * pad, s(20)),
                            t,
                            Font::Caption,
                            tone,
                        ));
                        y += s(40);
                    }
                }
            }
        }
        fold_end(&mut v, y);
        y = end_card(&mut v, ci, y) + gap;

        // ---- every NUT variable (always shown)
        let all = vals.as_ref().map(|v| v.vars.clone()).unwrap_or_default();
        if !all.is_empty() {
            let ci = begin_card(&mut v, x, y, cw);
            let hy = card_header(
                &mut v,
                x,
                y,
                cw,
                &match l {
                    Lang::Zh => format!("全部 NUT 變數（{} 項）", all.len()),
                    Lang::En => format!("All NUT variables ({})", all.len()),
                    Lang::Ja => format!("すべての NUT 変数（{} 項目）", all.len()),
                },
                None,
                dpi,
            );
            y = seam(&mut v, x, hy, cw, dpi);
            let rows = all.len().div_ceil(2) as i32;
            let colw = (cw - 2 * pad) / 2;
            for (i, (k, val)) in all.iter().enumerate() {
                let col = (i as i32) / rows;
                let row = (i as i32) % rows;
                let cx = x + pad + col * colw;
                let cy = y + s(10) + row * s(24);
                v.push(El::Text(
                    Rect::new(cx, cy, colw * 45 / 100, s(20)),
                    crate::nutnames::var(k, l)
                        .map(str::to_string)
                        .unwrap_or_else(|| k.clone()),
                    Font::Caption,
                    Tone::Secondary,
                ));
                v.push(El::Text(
                    Rect::new(cx + colw * 45 / 100, cy, colw * 55 / 100 - s(8), s(20)),
                    crate::nutnames::value(k, val, l),
                    Font::Caption,
                    Tone::Primary,
                ));
            }
            y = end_card(&mut v, ci, y + s(16) + rows * s(24)) + gap;
        }
        if let Some(m) = menu {
            v.push(m);
        }

        (v, y + s(24))
    }
}

impl UpsPage {
    fn build_settings(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Built<UpsHit, UpsField> {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let gap = s(m::CARD_GAP).max(s(12));
        let on = self.connected && self.view.is_some();
        let mut v: Vec<El<UpsHit, UpsField>> = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let st = self.status();
        // ---- settings: connection card
        let saved = self.view.as_ref().map(|v| v.config.clone()).unwrap_or_default();
        let editing = self.editing;
        let ci = begin_card(&mut v, x, y, cw);
        let (link, ltone) = match st.map(|s| &s.link) {
            Some(UpsLink::Connected) => (
                format!(
                    "{}{}",
                    tr(l, "已連線：", "Connected: "),
                    st.map(|s| s.target.clone()).unwrap_or_default()
                ),
                Tone::Ok,
            ),
            Some(UpsLink::Connecting) => (tr(l, "連線中…", "Connecting…").into(), Tone::Caution),
            Some(UpsLink::Failed(e)) => (format!("{}{e}", tr(l, "無法連線：", "Cannot connect: ")), Tone::Err),
            _ => (tr(l, "未監控", "Not monitoring").into(), Tone::Muted),
        };
        let top = y;
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "NUT 伺服器連線", "NUT server"),
            Some((link, ltone)),
            dpi,
        );
        v.push(El::Toggle(
            crate::form::toggle_rect(x + cw, header_mid(top, hy), dpi),
            UpsHit::Enabled,
            saved.enabled,
            on && !self.busy,
        ));
        y = seam(&mut v, x, hy, cw, dpi);
        let pw = if st.is_some_and(|s| s.password_set) {
            tr(l, "已設定", "Set")
        } else {
            tr(l, "未設定", "Not set")
        };
        let rows = [
            (
                tr(l, "伺服器", "Server").to_string(),
                if saved.host.is_empty() {
                    tr(l, "未設定", "Not set").to_string()
                } else {
                    format!("{}:{}", saved.host, saved.port)
                },
                Tone::Primary,
            ),
            (
                tr(l, "UPS 名稱", "UPS name").to_string(),
                saved.ups_name.clone(),
                Tone::Primary,
            ),
            (
                tr(l, "帳號", "User").to_string(),
                if saved.username.is_empty() {
                    "—".into()
                } else {
                    saved.username.clone()
                },
                Tone::Primary,
            ),
            (tr(l, "密碼", "Password").to_string(), pw.to_string(), Tone::Primary),
            (
                tr(l, "輪詢間隔", "Poll interval").to_string(),
                match l {
                    Lang::Zh => format!("{} 秒", saved.poll_secs),
                    Lang::En => format!("{} s", saved.poll_secs),
                    Lang::Ja => format!("{} 秒", saved.poll_secs),
                },
                Tone::Primary,
            ),
        ];
        let ry = value_rows(&mut v, x, y, cw, &rows, dpi, ms);
        let label = tr(l, "編輯", "Edit");
        v.push(El::Subtle(
            crate::form::row_end_rect(x + cw, y + s(8) + s(15), label, dpi, ms),
            UpsHit::Edit(Sect::Conn),
            label.into(),
            on && editing.is_none(),
        ));
        y = end_card(&mut v, ci, ry + s(6));
        y += gap;

        // ---- settings: automatic shutdown (expander: the switch opens its settings)
        let ci = begin_card(&mut v, x, y, cw);
        let top = y;
        let desc = if saved.shutdown.enabled {
            match l {
                Lang::Zh => format!(
                    "電池供電且電量低於 {}% 或剩餘少於 {}，{} 秒後{}",
                    saved.shutdown.battery_percent,
                    duration(l, saved.shutdown.runtime_secs as u64),
                    saved.shutdown.delay_secs,
                    Self::action_label(l, saved.shutdown.action)
                ),
                Lang::En => format!(
                    "On battery below {}% or {} left: {} after {} s",
                    saved.shutdown.battery_percent,
                    duration(l, saved.shutdown.runtime_secs as u64),
                    Self::action_label(l, saved.shutdown.action),
                    saved.shutdown.delay_secs
                ),
                Lang::Ja => format!(
                    "バッテリー給電中に残量 {}% 未満または残り {} 未満で、{} 秒後に{}",
                    saved.shutdown.battery_percent,
                    duration(l, saved.shutdown.runtime_secs as u64),
                    saved.shutdown.delay_secs,
                    Self::action_label(l, saved.shutdown.action)
                ),
            }
        } else {
            // Off: the switch says so; no explanation.
            String::new()
        };
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "低電量自動關機", "Shut down on low battery"),
            (!desc.is_empty()).then_some((desc, Tone::Secondary)),
            dpi,
        );
        v.push(El::Toggle(
            crate::form::toggle_rect(x + cw, header_mid(top, hy), dpi),
            UpsHit::ShutdownOn,
            saved.shutdown.enabled,
            on && !self.busy,
        ));
        y = hy;
        if saved.shutdown.enabled {
            y = seam(&mut v, x, y, cw, dpi);
            let rows = [
                (
                    tr(l, "動作", "Action").to_string(),
                    Self::action_label(l, saved.shutdown.action).to_string(),
                    Tone::Primary,
                ),
                (
                    tr(l, "電量低於", "Charge below").to_string(),
                    format!("{} %", saved.shutdown.battery_percent),
                    Tone::Primary,
                ),
                (
                    tr(l, "或剩餘時間低於", "or runtime below").to_string(),
                    duration(l, saved.shutdown.runtime_secs as u64),
                    Tone::Primary,
                ),
                (
                    tr(l, "倒數", "Countdown").to_string(),
                    match l {
                        Lang::Zh => format!("{} 秒", saved.shutdown.delay_secs),
                        Lang::En => format!("{} s", saved.shutdown.delay_secs),
                        Lang::Ja => format!("{} 秒", saved.shutdown.delay_secs),
                    },
                    Tone::Primary,
                ),
            ];
            let ry = value_rows(&mut v, x, y, cw, &rows, dpi, ms);
            let label = tr(l, "編輯", "Edit");
            v.push(El::Subtle(
                crate::form::row_end_rect(x + cw, y + s(8) + s(15), label, dpi, ms),
                UpsHit::Edit(Sect::Shutdown),
                label.into(),
                on && editing.is_none(),
            ));
            y = ry + s(6);
        }
        y = end_card(&mut v, ci, y);
        y += gap;

        // ---- settings: scheduled self-test (the switch saves; "編輯" opens its dialog)
        let ci = begin_card(&mut v, x, y, cw);
        let top = y;
        let st_cfg = saved.self_test;
        let kind = if st_cfg.deep {
            tr(l, "完整", "full")
        } else {
            tr(l, "快速", "quick")
        };
        let desc: String = if st_cfg.enabled {
            match l {
                Lang::Zh => format!(
                    "每 {} 天 {} 執行{}測試；結果不是「通過」就發出告警",
                    st_cfg.every_days,
                    hhmm(st_cfg.at_minute),
                    kind
                ),
                Lang::En => format!(
                    "A {kind} test every {} days at {}; anything but \"passed\" raises an alert",
                    st_cfg.every_days,
                    hhmm(st_cfg.at_minute)
                ),
                Lang::Ja => format!(
                    "{} 日ごと {} に{}テスト。「合格」以外は警告",
                    st_cfg.every_days,
                    hhmm(st_cfg.at_minute),
                    kind
                ),
            }
        } else {
            String::new()
        };
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "定時自我測試", "Scheduled self-test"),
            (!desc.is_empty()).then_some((desc, Tone::Secondary)),
            dpi,
        );
        v.push(El::Toggle(
            crate::form::toggle_rect(x + cw, header_mid(top, hy), dpi),
            UpsHit::SelfTestOn,
            st_cfg.enabled,
            on && !self.busy,
        ));
        y = hy;
        if st_cfg.enabled {
            y = seam(&mut v, x, y, cw, dpi);
            let last = self
                .status()
                .and_then(|s| s.self_test.last_at.map(|at| (s.self_test.clone(), at)))
                .map(|(t, at)| format!("{}（{}）", t.last_result, crate::inbox::full_time(at, self.utc_offset)))
                .unwrap_or_else(|| "—".into());
            let rows = [
                (
                    tr(l, "間隔", "Every").to_string(),
                    match l {
                        Lang::En => format!("{} days", st_cfg.every_days),
                        _ => format!("{} 天", st_cfg.every_days),
                    },
                    Tone::Primary,
                ),
                (tr(l, "時間", "Time").to_string(), hhmm(st_cfg.at_minute), Tone::Primary),
                (tr(l, "類型", "Kind").to_string(), kind.to_string(), Tone::Primary),
                (tr(l, "上次結果", "Last result").to_string(), last, Tone::Primary),
            ];
            let ry = value_rows(&mut v, x, y, cw, &rows, dpi, ms);
            let label = tr(l, "編輯", "Edit");
            v.push(El::Subtle(
                crate::form::row_end_rect(x + cw, y + s(8) + s(15), label, dpi, ms),
                UpsHit::Edit(Sect::SelfTest),
                label.into(),
                on && editing.is_none(),
            ));
            y = ry + s(6);
        }
        y = end_card(&mut v, ci, y) + s(m::CARD_GAP);

        // Runtime learned from real discharges (shorter than the UPS's own estimate after the
        // 2026-12-14 outage); cleared after a battery replacement.
        let ci = begin_card(&mut v, x, y, cw);
        let cal = self.status().and_then(|s| s.calibration).filter(|c| c.discharges > 0);
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "剩餘時間校正", "Runtime calibration"),
            Some((
                tr(
                    l,
                    "依實際停電放電重新估計；換電池後請清除",
                    "Re-estimated from real outages; clear it after replacing the battery",
                )
                .into(),
                Tone::Secondary,
            )),
            dpi,
        );
        y = seam(&mut v, x, hy, cw, dpi);
        let rows = match cal {
            Some(c) => vec![
                (
                    tr(l, "學習次數", "Discharges learned").to_string(),
                    c.discharges.to_string(),
                    Tone::Primary,
                ),
                (
                    tr(l, "滿電、負載 20% 時", "Full, at 20 % load").to_string(),
                    c.estimate(100.0, 20.0)
                        .map(|sec| match l {
                            Lang::En => format!("{:.0} min", sec / 60.0),
                            _ => format!("{:.0} 分", sec / 60.0),
                        })
                        .unwrap_or_else(|| "—".into()),
                    Tone::Primary,
                ),
                (
                    tr(l, "上次學習", "Last learned").to_string(),
                    full_time(c.last_at, self.utc_offset),
                    Tone::Primary,
                ),
            ],
            None => vec![(
                tr(l, "狀態", "State").to_string(),
                tr(
                    l,
                    "尚未學習（使用 UPS 回報的剩餘時間）",
                    "Nothing learned (the UPS's own estimate is used)",
                )
                .to_string(),
                Tone::Secondary,
            )],
        };
        let ry = value_rows(&mut v, x, y, cw, &rows, dpi, ms);
        let label = tr(l, "清除校正", "Clear");
        let w = nlm_fluent::widgets::admin_button_width(label, dpi, ms);
        v.push(El::Admin(
            Rect::new(x + cw - pad - w, y + s(8), w, s(30)),
            UpsHit::ResetCalibration,
            label.into(),
            cal.is_some() && !self.busy && editing.is_none(),
        ));
        y = end_card(&mut v, ci, ry + s(6));
        // Result of a switch saved from a header.
        if editing.is_none() {
            let note = if self.busy {
                Some((tr(l, "儲存中…", "Saving…").to_string(), Tone::Caution))
            } else {
                match &self.result {
                    Some(Err(e)) => Some((e.clone(), Tone::Err)),
                    _ => None,
                }
            };
            if let Some((t, tone)) = note {
                v.push(El::Text(Rect::new(x, y + s(8), cw, s(20)), t, Font::Caption, tone));
                y += s(30);
            }
        }
        (v, y + s(24))
    }

    /// The card being edited, as a dialog (doc §10).
    fn edit_dialog(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<UpsHit, UpsField>>> {
        let sect = self.editing?;
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let pad = s(m::CARD_PAD);
        let on = self.connected && self.view.is_some();
        let st = self.status();
        let mut v: Vec<El<UpsHit, UpsField>> = Vec::new();
        let title = match sect {
            Sect::Conn => tr(l, "NUT 伺服器連線", "NUT server"),
            Sect::Shutdown => tr(l, "低電量自動關機", "Shut down on low battery"),
            Sect::SelfTest => tr(l, "定時自我測試", "Scheduled self-test"),
        };
        let (dlg, y) = begin_dialog(&mut v, panel, s(720), title, dpi);
        let (x, cw) = (dlg.x, dlg.w);
        let y = y - s(14);
        let bottom = match sect {
            Sect::Conn => {
                let mut ry = y + s(14);
                let host = field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "伺服器位址", "Server address"),
                    UpsField::Host,
                    match l {
                        Lang::Zh => "例如 192.168.137.92",
                        Lang::En => "e.g. 192.168.137.92",
                        Lang::Ja => "例：192.168.137.92",
                    },
                    s(220),
                    dpi,
                );
                let direct = self.view.as_ref().and_then(|v| v.reservations.first()).is_some();
                let label = tr(l, "使用直連 NAS 位址", "Use the direct-link NAS");
                v.push(El::Button(
                    Rect::new(host.right() + s(8), ry, bw(ms, label, dpi), s(32)),
                    UpsHit::UseDirect,
                    label.into(),
                    false,
                    on && direct,
                ));
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "埠", "Port"),
                    UpsField::Port,
                    "3493",
                    s(100),
                    dpi,
                );
                ry += s(44);
                let name = field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "UPS 名稱", "UPS name"),
                    UpsField::Name,
                    "qnapups",
                    s(220),
                    dpi,
                );
                let label = tr(l, "搜尋", "Find");
                v.push(El::Button(
                    Rect::new(name.right() + s(8), ry, bw(ms, label, dpi), s(32)),
                    UpsHit::FindNames,
                    label.into(),
                    false,
                    on && !self.working,
                ));
                ry += s(40);
                match &self.names {
                    Some(Ok(list)) if list.len() > 1 => {
                        let mut bx = name.x;
                        for (i, n) in list.iter().take(8).enumerate() {
                            let w = bw(ms, n, dpi);
                            v.push(El::Button(
                                Rect::new(bx, ry, w, s(28)),
                                UpsHit::UseName(i),
                                n.clone(),
                                false,
                                on,
                            ));
                            bx += w + s(6);
                        }
                        ry += s(36);
                    }
                    Some(Ok(list)) if list.is_empty() => {
                        v.push(El::Text(
                            Rect::new(name.x, ry, cw - (name.x - x) - pad, s(20)),
                            tr(l, "伺服器上沒有 UPS。", "No UPS on the server.").into(),
                            Font::Caption,
                            Tone::Caution,
                        ));
                        ry += s(26);
                    }
                    Some(Err(e)) => {
                        v.push(El::Text(
                            Rect::new(name.x, ry, cw - (name.x - x) - pad, s(20)),
                            e.clone(),
                            Font::Caption,
                            Tone::Err,
                        ));
                        ry += s(26);
                    }
                    _ => {}
                }
                ry += s(4);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "帳號", "User"),
                    UpsField::User,
                    QNAP_USER,
                    s(220),
                    dpi,
                );
                ry += s(44);
                let pw_label = if self.password_stored() {
                    tr(l, "密碼（已設定；留空＝不變更）", "Password (set; empty = keep)")
                } else if self.server_changed() && st.is_some_and(|s| s.password_set) {
                    tr(l, "密碼（請重新輸入）", "Password (enter it again)")
                } else {
                    tr(l, "密碼", "Password")
                };
                field_row(&mut v, x, ry, cw, pw_label, UpsField::Password, "", s(220), dpi);
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "輪詢間隔（秒）", "Poll interval (s)"),
                    UpsField::Poll,
                    "2",
                    s(100),
                    dpi,
                );
                ry += s(44);
                v.push(El::Text(
            Rect::new(x + pad, ry, cw - 2 * pad, s(20)),
            tr(
                l,
                "QNAP 的網路 UPS 帳號固定為 admin／123456；伺服器需在「控制台 → 外接裝置 → UPS」允許這台電腦的位址。",
                "QNAP's network UPS account is admin / 123456; allow this PC's address under Control Panel → External Device → UPS.",
            )
            .into(),
            Font::Caption,
            Tone::Muted,
        ));
                ry += s(30);
                // Test and search, each with its own result line.
                let mut bx = x + pad;
                for (hit, label) in [
                    (UpsHit::Test, tr(l, "測試連線", "Test")),
                    (UpsHit::Scan, tr(l, "搜尋 NUT 伺服器", "Find NUT servers")),
                ] {
                    let w = bw(ms, label, dpi);
                    v.push(El::Button(
                        Rect::new(bx, ry, w, s(30)),
                        hit,
                        label.into(),
                        false,
                        on && !self.working,
                    ));
                    bx += w + s(8);
                }
                ry += s(38);
                let test_note = match (&self.test, self.working) {
                    (_, true) => Some((tr(l, "處理中…", "Working…").to_string(), Tone::Caution)),
                    (Some(Ok(names)), _) => Some((
                        format!(
                            "{}{}",
                            tr(
                                l,
                                "測試：連線成功，伺服器上的 UPS：",
                                "Test: connected; UPS on the server: "
                            ),
                            names.join("、")
                        ),
                        Tone::Ok,
                    )),
                    (Some(Err(e)), _) => Some((format!("{}{e}", tr(l, "測試：", "Test: ")), Tone::Err)),
                    (None, false) => None,
                };
                if let Some((note, tone)) = test_note {
                    v.push(El::Text(
                        Rect::new(x + pad, ry, cw - 2 * pad, s(20)),
                        note,
                        Font::Caption,
                        tone,
                    ));
                    ry += s(26);
                }
                match &self.scan {
                    Some(Ok(h)) if h.is_empty() => {
                        v.push(El::Text(
                            Rect::new(x + pad, ry, cw - 2 * pad, s(20)),
                            match l {
                                Lang::Zh => format!("搜尋：{}.1–254 沒有開著 3493 埠的主機。", self.scan_prefix),
                                Lang::En => {
                                    format!("Search: no host with port 3493 open in {}.1–254.", self.scan_prefix)
                                }
                                Lang::Ja => format!(
                                    "検索：{}.1–254 にポート 3493 が開いているホストはありません。",
                                    self.scan_prefix
                                ),
                            },
                            Font::Caption,
                            Tone::Caution,
                        ));
                        ry += s(26);
                    }
                    Some(Ok(hosts)) => {
                        let label = tr(l, "搜尋到（點選以填入）：", "Found (click to use):");
                        v.push(El::Text(
                            Rect::new(x + pad, ry + s(5), s(200), s(20)),
                            label.into(),
                            Font::Caption,
                            Tone::Secondary,
                        ));
                        let mut hx = x + pad + ms.text_width(label, Font::Caption) + s(8);
                        for (i, h) in hosts.iter().take(6).enumerate() {
                            let w = bw(ms, h, dpi);
                            v.push(El::Button(
                                Rect::new(hx, ry, w, s(28)),
                                UpsHit::UseHost(i),
                                h.clone(),
                                false,
                                on,
                            ));
                            hx += w + s(6);
                        }
                        ry += s(36);
                    }
                    Some(Err(e)) => {
                        v.push(El::Text(
                            Rect::new(x + pad, ry, cw - 2 * pad, s(20)),
                            format!("{}{e}", tr(l, "搜尋：", "Search: ")),
                            Font::Caption,
                            Tone::Err,
                        ));
                        ry += s(26);
                    }
                    None => {}
                }
                ry = self.save_row(&mut v, x, ry + s(6), cw, dpi, ms);
                ry
            }
            Sect::SelfTest => {
                let mut ry = y + s(14);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "每幾天測試一次（1–90）", "Every how many days (1–90)"),
                    UpsField::TestDays,
                    "14",
                    s(100),
                    dpi,
                );
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "時間（HH:MM，本機時間）", "Time (HH:MM, local)"),
                    UpsField::TestAt,
                    "03:00",
                    s(100),
                    dpi,
                );
                ry += s(44);
                // One choice of two: a pill segmented control (Tor ui-design §6.2).
                let kx = row_label(&mut v, x, ry, cw, tr(l, "類型", "Kind"), dpi);
                crate::form::segments(
                    &mut v,
                    kx,
                    ry + s(2),
                    &[
                        (UpsHit::TestKind(false), tr(l, "快速", "Quick"), !self.test_deep),
                        (UpsHit::TestKind(true), tr(l, "完整", "Full"), self.test_deep),
                    ],
                    on,
                    dpi,
                    ms,
                );
                ry += s(44);
                let note = if self.test_deep {
                    tr(
                        l,
                        "完整測試會讓電池放電到較低電量、時間較長；測試期間若停電，可供電的時間會變短。",
                        "A full test runs the battery further down and takes longer; a power cut during it leaves less runtime.",
                    )
                } else {
                    tr(
                        l,
                        "只在市電供電、沒有關機倒數時執行；電腦關機或睡眠錯過時間時，6 小時內補做。結果不是「通過」（警告、失敗、中止或沒有回報）都會發出告警。",
                        "Runs on mains only and never during a shutdown countdown; a time missed while the PC was off is made up within 6 hours. Anything but \"passed\" (warning, failure, aborted or no result) raises an alert.",
                    )
                };
                let lines = crate::form::para_lines(ms, note, Font::Caption, cw - 2 * pad);
                v.push(El::Para(
                    Rect::new(x + pad, ry, cw - 2 * pad, lines * s(18)),
                    note.into(),
                    Font::Caption,
                    if self.test_deep { Tone::Caution } else { Tone::Muted },
                ));
                ry += lines * s(18) + s(14);
                ry = self.save_row(&mut v, x, ry, cw, dpi, ms);
                ry
            }
            Sect::Shutdown => {
                let mut ry = y + s(14);
                let ax = row_label(&mut v, x, ry, cw, tr(l, "動作", "Action"), dpi);
                let caps = st.map(|s| s.power).unwrap_or_default();
                // One choice of three; an impossible one is greyed (Tor ui-design §6.2).
                let items: Vec<_> = ACTIONS
                    .iter()
                    .map(|a| {
                        let possible = match a {
                            StopAction::Shutdown => true,
                            StopAction::Hibernate => caps.hibernate,
                            StopAction::Sleep => caps.sleep,
                        };
                        (
                            UpsHit::Action(*a),
                            Self::action_label(l, *a),
                            self.action == *a,
                            possible,
                        )
                    })
                    .collect();
                crate::form::segments_each(&mut v, ax, ry + s(2), &items, on, dpi, ms);
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "電量低於（%）", "Charge below (%)"),
                    UpsField::Battery,
                    "30",
                    s(100),
                    dpi,
                );
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "或剩餘時間低於（秒）", "or runtime below (s)"),
                    UpsField::Runtime,
                    "120",
                    s(100),
                    dpi,
                );
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "倒數（秒）", "Countdown (s)"),
                    UpsField::Delay,
                    "60",
                    s(100),
                    dpi,
                );
                ry += s(44);
                v.push(El::Text(
            Rect::new(x + pad, ry, cw - 2 * pad, s(36)),
            tr(
                l,
                "只在電池供電時判斷；UPS 回報電池電量低（LB）或 NUT 伺服器要求關機（FSD）時也會倒數。倒數中可取消，電力恢復會自動取消。休眠／睡眠無法使用時改為關機。",
                "Only on battery; the countdown also starts on low battery (LB) or a forced shutdown (FSD). It can be cancelled and stops when the power is back. Without hibernate / sleep the PC shuts down.",
            )
            .into(),
            Font::Caption,
            Tone::Muted,
        ));
                ry += s(40);
                ry = self.save_row(&mut v, x, ry, cw, dpi, ms);
                ry
            }
        };
        let _ = (pad, on, st);
        end_dialog(&mut v, panel, bottom, dpi);
        Some(v)
    }

    /// Save / Cancel at the bottom of an open card, with the result; returns the y below.
    fn save_row(&self, v: &mut Vec<El<UpsHit, UpsField>>, x: i32, y: i32, cw: i32, dpi: u32, ms: &dyn Measure) -> i32 {
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let pad = s(m::CARD_PAD);
        let on = self.connected && self.view.is_some();
        let save = tr(l, "儲存", "Save");
        let cancel = tr(l, "取消", "Cancel");
        // Save (primary, shield) and Cancel, centred under the content (Tor ui-design §6.5).
        let (save_r, _) = crate::form::dialog_buttons(
            v,
            x,
            y,
            cw,
            (UpsHit::Save, save, true, on && !self.busy),
            (UpsHit::Cancel, cancel, !self.busy),
            dpi,
            ms,
        );
        let (note, tone) = if self.busy {
            (tr(l, "儲存中…", "Saving…").to_string(), Tone::Caution)
        } else {
            match (&self.result, self.current()) {
                (_, Err(e)) => (e, Tone::Err),
                (Some(Err(e)), _) => (e.clone(), Tone::Err),
                _ => (String::new(), Tone::Muted),
            }
        };
        v.push(El::Text(
            Rect::new(x + pad, y + s(6), (save_r.x - x - pad - s(8)).max(0), s(20)),
            note,
            Font::Caption,
            tone,
        ));
        y + s(32)
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form::Hit;
    use nlm_core::ups::{Countdown, UpsValues};
    use nlm_fluent::frame::{ApproxMeasure, Frame};
    use nlm_fluent::theme::Theme;

    /// A 30-day history (600 samples, as the service sends) with events: laying out and
    /// drawing the whole page stays quick (2026-12-17: 30 days was nearly unusable).
    #[test]
    fn thirty_days_draw_quickly() {
        use crate::form::FormPage;
        use nlm_fluent::frame::{draw_shape, ApproxMeasure, Frame, Op};
        use nlm_fluent::theme::{Accent, Theme};
        let mut p = page();
        p.range = RANGES.iter().position(|h| *h == 720).unwrap();
        let day = 86_400;
        let t1 = 1_797_000_000;
        let samples = (0..600)
            .map(|i| UpsSample {
                ts: t1 - 30 * day + i * (30 * day / 600),
                status: if i % 97 == 0 { "OB".into() } else { "OL".into() },
                charge: Some(100.0 - (i % 13) as f64),
                load: Some(20.0 + (i % 29) as f64),
                input_voltage: Some(110.0 + (i % 7) as f64),
                output_voltage: Some(110.0),
            })
            .collect();
        p.apply(UiEvent::UpsHistory(samples, UpsStats::default()));
        let m = ApproxMeasure { dpi: 144 };
        let panel = Rect::new(300, 0, 1500, 4000);
        let t = Theme::new(true, Accent::default());
        let (w, h) = (1800, 4000);
        let mut buf = vec![0u32; (w * h) as usize];
        let started = std::time::Instant::now();
        for _ in 0..3 {
            let mut f = Frame::default();
            p.page_paint(&mut f, panel, 144, &t, &m, None, None);
            let mut c = nlm_fluent::canvas::Canvas::new(w, h, &mut buf);
            for op in &f.ops {
                if !matches!(op, Op::Text(_)) {
                    draw_shape(&mut c, op);
                }
            }
        }
        let per_frame = started.elapsed() / 3;
        assert!(
            per_frame < std::time::Duration::from_millis(250),
            "{per_frame:?} a frame (debug build)"
        );
    }

    /// Tor ui-design §5.5: a new range rearranges the drawn lines over 0.45 s, the read-out
    /// waits until they land; zooming does not rearrange.
    #[test]
    fn range_change_rearranges_the_lines() {
        use nlm_fluent::frame::ApproxMeasure;
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 1000, 4000);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let hist = |hours: i64, base: f64| {
            (0..=60)
                .map(|i| UpsSample {
                    ts: now - hours * 3600 + i * hours * 60,
                    status: "OL".into(),
                    charge: Some(base + (i % 5) as f64),
                    load: Some(20.0),
                    input_voltage: Some(110.0),
                    output_voltage: Some(110.0),
                })
                .collect::<Vec<_>>()
        };
        let probes = |p: &UpsPage| {
            p.build(panel, 96, &m)
                .0
                .iter()
                .filter(|e| matches!(e, El::Probe(_)))
                .count()
        };
        let lines = |p: &UpsPage| {
            p.build(panel, 96, &m)
                .0
                .into_iter()
                .filter_map(|e| match e {
                    El::Line(l, ..) => Some(l),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut p = page();
        let t = std::time::Instant::now();
        p.form.clock = Some(t);
        p.apply(UiEvent::UpsHistory(hist(24, 50.0), UpsStats::default()));
        let before = lines(&p);
        assert_eq!(probes(&p), 2);
        p.click(UpsHit::Range(3));
        p.apply(UiEvent::UpsHistory(hist(168, 80.0), UpsStats::default()));
        // At the start the lines are where they were; the read-out waits.
        let start = lines(&p);
        assert_eq!(probes(&p), 0);
        assert!(p.form.animating(t));
        let first = |ls: &Vec<Vec<(f32, f32)>>| ls.iter().map(|l| l[0]).collect::<Vec<_>>();
        for (a, b) in first(&before).iter().zip(first(&start)) {
            assert!((a.0 - b.0).abs() < 1.5 && (a.1 - b.1).abs() < 1.5, "{a:?} {b:?}");
        }
        // Midway it differs from both; after 0.45 s the chart is the plain new one.
        p.form.clock = Some(t + std::time::Duration::from_millis(225));
        assert_ne!(first(&lines(&p)), first(&start));
        p.form.clock = Some(t + std::time::Duration::from_millis(crate::form::MORPH_MS + 1));
        assert_eq!(probes(&p), 2);
        assert!(!p
            .form
            .animating(t + std::time::Duration::from_millis(crate::form::MORPH_MS + 1)));
        // A zoom (and its reset) loads history without rearranging.
        p.zoom = Some((now - 7200, now - 3600));
        p.click(UpsHit::Range(4));
        assert!(p.morph_from.is_none());
    }

    fn page() -> UpsPage {
        let mut p = UpsPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Ups(Box::new(UpsView {
            config: UpsConfig::default(),
            status: UpsStatus {
                link: UpsLink::Connected,
                values: Some(UpsValues {
                    status: "OB DISCHRG".into(),
                    battery_charge: Some(42.0),
                    ..Default::default()
                }),
                countdown: Some(Countdown {
                    action: StopAction::Shutdown,
                    remaining_secs: 30,
                }),
                ..Default::default()
            },
            host: "192.168.137.1".parse().unwrap(),
            reservations: vec![nlm_core::config::Reservation {
                mac: "00:08:9b:00:00:01".into(),
                ip: "192.168.137.92".parse().unwrap(),
                label: "NAS".into(),
            }],
        })));
        p
    }

    /// The expanded event list keeps its height and scrolls inside its card.
    #[test]
    fn expanded_events_scroll_in_their_card() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = page();
        if let Some(v) = &mut p.view {
            v.status.countdown = None;
            v.status.events = (0..30)
                .map(|i| nlm_core::ups::UpsLogEntry {
                    ts: 1_795_300_000 + i * 60,
                    level: "info".into(),
                    text: format!("event {i}"),
                })
                .collect();
        }
        let height = |p: &UpsPage| p.build(panel, 96, &m).1;
        let collapsed = height(&p);
        p.click(UpsHit::ToggleEvents);
        let expanded = height(&p);
        assert!(
            expanded - collapsed <= 4 * 44 + 8,
            "10 rows, not 30: {collapsed} → {expanded}"
        );
        let (list, max) = p.events_view.get().expect("a scrolling list");
        assert!(max > 0);
        // The wheel over the list scrolls the list, not the page.
        p.form.mouse = Some((list.x + 20, list.y + 20 - p.form.scroll));
        assert!(p.page_wheel(-120, panel, 96, &m));
        assert!(p.events_scroll > 0 && p.form.scroll == 0);
        let (els, _) = p.build(panel, 96, &m);
        assert!(els.iter().any(|e| matches!(e, El::Clip(Some(_)))));
        // Its scroll bar can be grabbed and dragged to either end.
        let bar = els
            .iter()
            .find_map(|e| match e {
                El::Row(r, UpsHit::EventsBar, _) => Some(*r),
                _ => None,
            })
            .expect("a scroll bar to grab");
        let sy = p.form.scroll;
        assert_eq!(
            p.page_hit(bar.x + 4, bar.y + 4 - sy, panel, 96, &m),
            Some(crate::form::Hit::Do(UpsHit::EventsBar))
        );
        let grab = crate::form::Hit::Do(UpsHit::EventsBar);
        p.page_drag(grab, bar.x + 4, bar.bottom() + 50 - sy, panel, 96, &m);
        assert_eq!(p.events_scroll, max);
        p.page_drag(grab, bar.x + 4, bar.y - 50 - sy, panel, 96, &m);
        assert_eq!(p.events_scroll, 0);
        // Collapsing starts at the top again.
        p.click(UpsHit::ToggleEvents);
        assert_eq!(p.events_scroll, 0);
    }

    /// Scheduled self-test: the switch saves at once; the dialog sets interval, time, kind.
    #[test]
    fn scheduled_self_test_settings() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 860);
        let mut p = page();
        let mut cfg = UpsConfig {
            enabled: true,
            host: "192.168.137.92".into(),
            ups_name: "qnapups".into(),
            ..Default::default()
        };
        let view = |c: &UpsConfig| {
            UiEvent::Ups(Box::new(UpsView {
                config: c.clone(),
                status: UpsStatus::default(),
                host: "192.168.137.1".parse().unwrap(),
                reservations: Vec::new(),
            }))
        };
        p.apply(view(&cfg));
        p.click(UpsHit::SelfTestOn);
        match p.cmds.last().cloned() {
            Some(UiCommand::ApplyConfig(c)) => match *c {
                ConfigChange::Ups { ups, .. } => assert!(ups.self_test.enabled),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        cfg.self_test.enabled = true;
        p.busy = false;
        p.apply(view(&cfg));
        let (els, _) = p.build_settings(panel, 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Subtle(_, UpsHit::Edit(Sect::SelfTest), _, true))));
        p.click(UpsHit::Edit(Sect::SelfTest));
        assert!(p.edit_dialog(panel, 96, &m).is_some());
        p.form.refresh(UpsField::TestDays, "7");
        p.form.refresh(UpsField::TestAt, "4:30");
        p.click(UpsHit::TestKind(true));
        p.click(UpsHit::Save);
        match p.cmds.last().cloned() {
            Some(UiCommand::ApplyConfig(c)) => match *c {
                ConfigChange::Ups { ups, .. } => {
                    let s = ups.self_test;
                    assert_eq!((s.enabled, s.every_days, s.at_minute, s.deep), (true, 7, 270, true));
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        p.form.refresh(UpsField::TestAt, "25:00");
        assert!(p.current().is_err());
    }

    /// The learned runtime is shown on the UPS settings page, with an administrator's
    /// "clear" (a new battery) that runs elevated.
    #[test]
    fn calibration_card_and_reset() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(220, 0, 920, 900);
        let mut p = page();
        let view = |cal: Option<nlm_core::ups::RuntimeCalibration>| {
            UiEvent::Ups(Box::new(UpsView {
                config: UpsConfig {
                    enabled: true,
                    host: "192.168.137.92".into(),
                    ups_name: "qnapups".into(),
                    ..Default::default()
                },
                status: UpsStatus {
                    calibration: cal,
                    ..Default::default()
                },
                host: "192.168.137.1".parse().unwrap(),
                reservations: Vec::new(),
            }))
        };
        p.apply(view(None));
        let (els, _) = p.build_settings(panel, 96, &m);
        let texts: Vec<&String> = els
            .iter()
            .filter_map(|e| match e {
                El::Text(_, t, ..) => Some(t),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t.contains("剩餘時間校正")));
        assert!(
            els.iter()
                .any(|e| matches!(e, El::Admin(_, UpsHit::ResetCalibration, _, false))),
            "nothing learned: nothing to clear"
        );
        let mut learned = nlm_core::ups::RuntimeCalibration::default();
        learned.learn(1_797_212_065, 600.0);
        p.apply(view(Some(learned)));
        let (els, _) = p.build_settings(panel, 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Admin(_, UpsHit::ResetCalibration, _, true))));
        // 600 × 100 % / 20 % load = 3000 s = 50 min.
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Text(_, t, ..) if t.contains("50 分"))));
        p.click(UpsHit::ResetCalibration);
        assert_eq!(p.cmds.last(), Some(&UiCommand::ResetUpsCalibration));
        assert!(p.busy);
        p.apply(UiEvent::UpsCalibrationReset(Err("已取消".into())));
        assert!(!p.busy);
        assert_eq!(p.result, Some(Err("已取消".into())));
    }

    #[test]
    fn countdown_settings_and_apply() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = page();
        assert_eq!(p.state_label().1, Tone::Caution);
        let (els, _) = p.build(panel, 96, &m);
        let cancel = els
            .iter()
            .find_map(|e| match e {
                El::Button(r, UpsHit::CancelShutdown, ..) => Some(*r),
                _ => None,
            })
            .unwrap();
        let hit = p.page_hit(cancel.x + 5, cancel.y + 5, panel, 96, &m).unwrap();
        assert_eq!(hit, Hit::Do(UpsHit::CancelShutdown));
        p.page_up(hit);
        assert_eq!(p.cmds.last(), Some(&UiCommand::CancelShutdown));
        // Settings: enabling without a server is an error; with one it applies.
        assert!(!p.dirty());
        // The monitoring switch without a server opens the connection card instead of saving.
        let before = p.cmds.len();
        p.click(UpsHit::Enabled);
        assert_eq!(p.editing, Some(Sect::Conn));
        assert_eq!(p.cmds.len(), before);
        assert!(p.current().unwrap_err().contains("NUT server"));
        // QNAP's account is filled in; the clear button restores it.
        assert_eq!(p.form.text(UpsField::User), "admin");
        assert_eq!(p.form.text(UpsField::Password), "123456");
        // Test without a server: refused on the page, nothing sent.
        p.click(UpsHit::Test);
        assert!(matches!(p.test, Some(Err(_))) && p.cmds.len() == before);
        // "Use the direct-link NAS" fills the host and QNAP's UPS name.
        p.click(UpsHit::UseDirect);
        assert_eq!(p.form.text(UpsField::Host), "192.168.137.92");
        assert_eq!(p.form.text(UpsField::Name), "qnapups");
        // The name search lists the server's UPS; a single one is taken.
        p.form.refresh(UpsField::Name, "");
        p.click(UpsHit::FindNames);
        assert!(matches!(
            p.cmds.last(),
            Some(UiCommand::UpsTest { names_only: true, .. })
        ));
        p.apply(UiEvent::UpsNames(Ok(vec!["qnapups".into()])));
        assert_eq!(p.form.text(UpsField::Name), "qnapups");
        let m2 = ApproxMeasure { dpi: 96 };
        let els = p.modal(panel, 96, &m2).expect("the card opens as a dialog");
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Confirm(_, UpsHit::Save, _, true, true))));
        p.click(UpsHit::Save);
        match p.cmds.last().cloned() {
            Some(UiCommand::ApplyConfig(c)) => match *c {
                ConfigChange::Ups { ups, password } => {
                    assert!(ups.enabled);
                    assert_eq!(
                        (ups.host.as_str(), ups.ups_name.as_str(), ups.username.as_str()),
                        ("192.168.137.92", "qnapups", "admin")
                    );
                    assert_eq!(password, Some(Some("123456".into())));
                }
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
        p.apply(UiEvent::NetworkApplied(Ok(vec![])));
        assert_eq!(p.editing, None);
        // Power commands need a second click; others run at once.
        p.apply(UiEvent::UpsCommands(Ok(vec![
            "beeper.disable".into(),
            "load.off".into(),
        ])));
        p.click(UpsHit::Run(0));
        assert_eq!(p.cmds.last(), Some(&UiCommand::UpsRun("beeper.disable".into())));
        p.click(UpsHit::Run(1));
        assert_eq!(p.confirm, Some(1));
        p.click(UpsHit::Run(1));
        assert_eq!(p.cmds.last(), Some(&UiCommand::UpsRun("load.off".into())));
        // Scan uses the host's subnet; results can be picked.
        p.busy = false;
        p.click(UpsHit::Scan);
        assert_eq!(p.cmds.last(), Some(&UiCommand::UpsScan("192.168.137".into())));
        p.apply(UiEvent::UpsScanned(Ok(vec!["192.168.137.50".into()])));
        p.click(UpsHit::UseHost(0));
        assert_eq!(p.form.text(UpsField::Host), "192.168.137.50");
        // History draws.
        let samples = (0..10)
            .map(|i| UpsSample {
                ts: i * 60,
                status: if i > 5 { "OB".into() } else { "OL".into() },
                charge: Some(100.0 - i as f64),
                load: Some(20.0),
                ..Default::default()
            })
            .collect();
        p.apply(UiEvent::UpsHistory(samples, UpsStats::default()));
        // Live values feed the trend and the metric grid.
        for i in 0..5 {
            p.apply(UiEvent::UpsStatus(Box::new(UpsStatus {
                link: UpsLink::Connected,
                updated_at: Some(1000 + i),
                values: Some(UpsValues {
                    status: "OL".into(),
                    input_voltage: Some(228.0),
                    load: Some(20.0),
                    battery_charge: Some(100.0),
                    vars: vec![
                        ("battery.mfr.date".into(), "2022/01/01".into()),
                        ("input.transfer.high".into(), "294".into()),
                        ("input.transfer.low".into(), "176".into()),
                    ],
                    ..Default::default()
                }),
                ..Default::default()
            })));
        }
        assert_eq!(p.live.len(), 5);
        let mets = p.metrics(p.status().and_then(|s| s.values.as_ref()));
        assert!(mets[0].2.as_deref().is_some_and(|s| s.contains("176–294")));
        assert!(mets.iter().any(|m| m.0 == "電池年齡"), "{mets:?}");
        let t = Theme::new(true, nlm_fluent::theme::Accent::default());
        let mut f = Frame::default();
        p.page_paint(&mut f, panel, 96, &t, &m, None, None);
        let (els, h) = p.build(panel, 96, &m);
        assert!(h > 700 && els.iter().any(|e| matches!(e, El::Line(..))));
    }

    /// The live trend starts with the stored hour; a click on a history chart zooms in one
    /// step around the time under the pointer, a right click goes back.
    #[test]
    fn live_seed_and_zoom() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 1100, 900);
        let mut p = UpsPage::new(Lang::Zh);
        let now = now_secs();
        let status = |t: i64| UpsStatus {
            link: UpsLink::Connected,
            updated_at: Some(t),
            values: Some(UpsValues {
                status: "OL".into(),
                load: Some(24.0),
                battery_charge: Some(100.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        p.apply(UiEvent::UpsStatus(Box::new(status(now))));
        let stored: Vec<UpsSample> = [now - 7200, now - 3000, now - 2400, now - 600, now]
            .iter()
            .map(|t| UpsSample {
                ts: *t,
                status: "OL".into(),
                load: Some(20.0),
                charge: Some(100.0),
                ..Default::default()
            })
            .collect();
        p.apply(UiEvent::UpsRecent(stored.clone()));
        // Inside the hour and older than the first live point: 3 of 5.
        assert_eq!(
            p.live.iter().map(|l| l.0).collect::<Vec<_>>(),
            vec![now - 3000, now - 2400, now - 600, now]
        );
        p.apply(UiEvent::UpsRecent(stored.clone()));
        assert_eq!(p.live.len(), 4, "seeded once");

        // History: range 7 days; a drag over the middle third zooms to those days.
        p.range = 3;
        p.apply(UiEvent::UpsHistory(stored, UpsStats::default()));
        p.apply(UiEvent::Ups(Box::new(UpsView {
            config: UpsConfig::default(),
            status: status(now),
            host: "192.168.137.1".parse().unwrap(),
            reservations: vec![],
        })));
        let (els, _) = p.build(panel, 96, &m);
        let zone = els
            .iter()
            .find_map(|e| match e {
                El::Zone(r, UpsHit::Zoom) => Some(*r),
                _ => None,
            })
            .expect("zoomable");
        let grab = crate::form::Hit::Do(UpsHit::Zoom);
        let (x0, x1) = (zone.x + zone.w / 3, zone.x + 2 * zone.w / 3);
        p.form.mouse = Some((x0, zone.y + 5));
        assert!(p.page_drag(grab, x0 + 40, zone.y + 5, panel, 96, &m));
        assert!(p.page_drag(grab, x1, zone.y + 5, panel, 96, &m));
        // The dragged period is shaded while dragging.
        let (els, _) = p.build(panel, 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Fill(r, Tone::Accent, _) if r.x == x0 && r.right() == x1)));
        p.click(UpsHit::Zoom);
        assert_eq!(p.zoom, None, "a click does not zoom");
        p.page_release();
        let (a, b) = p.zoom.expect("zoomed");
        let week = 168 * 3600;
        assert!(((b - a) - week / 3).abs() < 3600, "{}", b - a);
        assert!((a - (now - week + week / 3)).abs() < 3600);
        assert_eq!(p.cmds.last(), Some(&UiCommand::LoadUpsRange(a, b)));
        // A press without moving is no zoom; a tiny drag gives at least two minutes.
        let _ = p.build(panel, 96, &m);
        p.form.mouse = Some((x0, zone.y + 5));
        p.page_release();
        assert_eq!(p.zoom, Some((a, b)));
        p.page_drag(grab, x0 + 7, zone.y + 5, panel, 96, &m);
        p.page_release();
        let (a2, b2) = p.zoom.unwrap();
        assert!(b2 - a2 >= ZOOM_MIN_SECS && a2 >= a && b2 <= b);
        assert!(p.unzoom());
        assert_eq!(p.zoom, None);
        assert_eq!(p.cmds.last(), Some(&UiCommand::LoadUps(168)));
        assert!(!p.unzoom());
        // A year is not zoomable.
        p.range = 5;
        let (els, _) = p.build(panel, 96, &m);
        assert!(!els.iter().any(|e| matches!(e, El::Zone(..))));
    }
}
