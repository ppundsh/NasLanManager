//! UPS page (M6, the features and layout of WinNUT-Client-RS with this app's interface): a
//! battery ring with the power-state indicators, the metric grid (WinNUT's rules for which
//! values to show), a live trend, the event list, device information, history charts
//! (voltages; load and charge) with statistics for 1 h – 1 year, instant commands, every NUT
//! variable, and the NUT connection and shutdown settings (applied through UAC).

use crate::bridge::{Asked, ConfigChange, Operation, Origin, UiCommand, UiEvent, UpsView};
pub(crate) use crate::form::line_count;
use crate::form::{
    begin_card, begin_dialog, bounds, bw, card_header, chart_probe, donut, duration, end_card, end_dialog, event_icons,
    event_markers, failure_row, field_row, fold_begin, fold_end, header_mid, notice_row, row_label, seam, time_chart,
    value_rows, Built, El, Failure, Form, FormPage, Notice, Series, Tone,
};
use crate::inbox::{civil, full_time};
use crate::text::{tr, Lang};
use nlm_core::ups::{
    CountdownReason, ShutdownNumber, ShutdownPolicy, StopAction, UpsConfig, UpsLink, UpsSample, UpsStats, UpsStatus,
    UpsValues,
};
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
    /// Also shut down when the UPS connection is lost on battery (saved at once).
    LinkLossOn,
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
    /// Read the settings again (after a failed read).
    Reload,
}

/// The settings cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sect {
    Conn,
    Shutdown,
    SelfTest,
}

/// The charge a scheduled self-test waits for, as the service applies it.
fn test_charge_rule(l: Lang) -> String {
    let pct = nlm_core::ups::SELF_TEST_MIN_CHARGE;
    match l {
        Lang::Zh => format!("電量達 {pct}% 以上（不檢查從未回報電量的 UPS）"),
        Lang::En => format!("Battery at {pct}% or more (not checked for a UPS that has never reported a charge)"),
        Lang::Ja => format!("バッテリー残量 {pct}% 以上（残量を報告したことがない UPS では確認しません）"),
    }
}

/// What happens to a scheduled self-test while the charge is lower.
fn test_charge_wait(l: Lang) -> String {
    let pct = nlm_core::ups::SELF_TEST_MIN_CHARGE;
    let hours = nlm_core::ups::SELF_TEST_GRACE_SECS / 3600;
    match l {
        Lang::Zh => format!(
            "電量低於 {pct}%，或曾回報電量的 UPS 沒有回報時，延後開始；排定時間後 {hours} 小時內未達 {pct}% 時不執行，並記錄在事件紀錄。"
        ),
        Lang::En => format!(
            "While the charge is below {pct}%, or missing from a UPS that has reported it before, the test is delayed. If the charge does not reach {pct}% within {hours} hours of the scheduled time, the test is not run and the reason is recorded in Events."
        ),
        Lang::Ja => format!(
            "残量が {pct}% 未満の場合、または残量を報告したことがある UPS が報告しない場合は、開始を延期します。予定時刻から {hours} 時間以内に {pct}% に達しない場合は実行せず、イベントログに記録します。"
        ),
    }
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
    /// Why the history asked for last could not be read (shown on the charts).
    history_error: Option<String>,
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
    /// Asked for the settings and not answered yet: nothing is saved from the old copy.
    stale: bool,
    /// The last failure of an operation asked for here.
    failure: Failure,
    /// The last read failed and no retry is in flight ("read again" or a status push asks).
    load_failed: bool,
    /// Why the settings could not be read; kept until a read succeeds.
    load_error: Notice,
    /// A status push has already retried the failed read.
    auto_retried: bool,
    working: bool,
    result: Option<Result<Vec<String>, String>>,
    pub connected: bool,
    pub cmds: Vec<UiCommand>,
}

fn digits(c: char) -> bool {
    c.is_ascii_digit()
}

/// The boxes of the automatic shutdown's numbers.
const NUMBERS: [(UpsField, ShutdownNumber); 3] = [
    (UpsField::Battery, ShutdownNumber::BatteryPercent),
    (UpsField::Runtime, ShutdownNumber::RuntimeSecs),
    (UpsField::Delay, ShutdownNumber::DelaySecs),
];

/// "The box: its limits", for a value outside them or no number at all.
fn number_issue(l: Lang, n: ShutdownNumber) -> String {
    let (name, unit) = match n {
        ShutdownNumber::BatteryPercent => (tr(l, "電量低於", "Charge below"), "%"),
        ShutdownNumber::RuntimeSecs => (tr(l, "剩餘時間低於", "Runtime below"), tr(l, "秒", "s")),
        ShutdownNumber::DelaySecs => (tr(l, "倒數", "Countdown"), tr(l, "秒", "s")),
    };
    let (min, max) = n.range().into_inner();
    match l {
        Lang::Zh => format!("{name}：允許範圍為 {min}～{max} {unit}"),
        Lang::En => format!("{name}: allowed range {min}–{max} {unit}"),
        Lang::Ja => format!("{name}：指定できる範囲は {min}～{max} {unit}"),
    }
}

/// What the check of the settings (nlm-core, English) says, for the space beside the buttons.
fn issue_text(l: Lang, e: &'static str) -> &'static str {
    match e {
        "UPS: the NUT server is missing or invalid" => tr(l, "伺服器位址不正確", "Invalid server address"),
        "UPS: port must be 1–65535" => tr(l, "埠：1～65535", "Port: 1–65535"),
        "UPS: invalid UPS name" => tr(l, "UPS 名稱不正確", "Invalid UPS name"),
        "UPS: poll interval must be 1–60 seconds" => tr(l, "輪詢間隔：1～60 秒", "Poll interval: 1–60 s"),
        "UPS self-test: every 1 to 90 days" => tr(l, "間隔：1～90 天", "Every 1–90 days"),
        other => other,
    }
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
            history_error: None,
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
            stale: false,
            failure: Failure::default(),
            load_failed: false,
            load_error: Notice::default(),
            auto_retried: false,
            working: false,
            result: None,
            connected: false,
            cmds: Vec::new(),
        };
        p.fill(&UpsConfig::default(), false);
        p
    }

    /// The UPS settings shown on the Settings page.
    pub fn settings(lang: Lang) -> Self {
        let mut p = Self::new(lang);
        p.settings_mode = true;
        p
    }

    /// Which of the two instances this is, for the answer to a save.
    fn origin(&self) -> Origin {
        if self.settings_mode {
            Origin::UpsSettings
        } else {
            Origin::Ups
        }
    }

    pub fn load(&mut self) {
        // What the page holds may be out of date until the answer arrives.
        self.stale = true;
        self.failure.ask();
        self.load_failed = false;
        self.zoom = None;
        self.cmds.push(UiCommand::LoadUps(RANGES[self.range]));
    }

    /// Whether the settings held may be saved from: false while they are being read again.
    /// The controls keep their look meanwhile (a read takes a moment; greying them out would
    /// flicker on every visit). They are greyed only after a read failed ([`Self::can_save`]).
    fn fresh(&self) -> bool {
        !self.stale
    }

    /// Whether what saves settings is shown as usable.
    fn can_save(&self) -> bool {
        self.connected && self.view.is_some() && self.load_error.why().is_none()
    }

    /// "Cannot read the UPS settings" with the reason and "read again", where the page shows
    /// results; nothing when it could. Returns the y below it.
    fn load_error_row(
        &self,
        v: &mut Vec<El<UpsHit, UpsField>>,
        at: (i32, i32, i32),
        dpi: u32,
        ms: &dyn Measure,
    ) -> i32 {
        let l = self.lang;
        let error = self.load_error.last();
        let text = match l {
            Lang::Zh => format!("無法讀取 UPS 設定：{error}"),
            Lang::En => format!("Cannot read the UPS settings: {error}"),
            Lang::Ja => format!("UPS の設定を読み取れません：{error}"),
        };
        let again = tr(l, "重新讀取", "Read again");
        let button = (UpsHit::Reload, again, self.connected && self.load_failed);
        notice_row(v, at, &self.load_error, text, Some(button), self.form.now(), dpi, ms)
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

    /// Puts `c` into the boxes. `password_set`: from the status that came with `c` (the
    /// page may not have stored it yet).
    fn fill(&mut self, c: &UpsConfig, password_set: bool) {
        use UpsField::*;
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
        // Shown as stored, typed or pasted: leaving characters out would make another number
        // of it ("1.5" → 15, "36000" → 3600). What is no number is refused on saving.
        for (field, n) in NUMBERS {
            f.set(
                field,
                &n.of(&mut c.shutdown.clone()).to_string(),
                32,
                ti::any_char,
                false,
            );
        }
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

    /// No server in the box, but a password typed or stored: the service deletes it when a
    /// server is saved later without it.
    fn unaddressed(&self) -> bool {
        self.form.text(UpsField::Host).trim().is_empty()
            && (!self.form.text(UpsField::Password).is_empty() || self.status().is_some_and(|s| s.password_set))
    }

    /// A stored password usable for the server in the boxes.
    fn password_stored(&self) -> bool {
        !self.server_changed() && self.status().is_some_and(|s| s.password_set)
    }

    /// Saves `c` (UAC). Only the connection dialog sends the password box; everything else
    /// keeps the stored password.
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
        self.cmds.push(UiCommand::ApplyConfig(
            self.origin(),
            Box::new(ConfigChange::Ups {
                ups: c,
                password: (self.editing == Some(Sect::Conn) && !pw.is_empty()).then_some(Some(pw)),
            }),
        ));
    }

    /// A switch in a card header: saved right away (like Windows settings).
    fn toggle_saved(&mut self, f: impl FnOnce(&mut UpsConfig)) {
        let Some((mut c, password_set)) = self.view.as_ref().map(|v| (v.config.clone(), v.status.password_set)) else {
            return;
        };
        if !self.fresh() {
            return;
        }
        f(&mut c);
        match c.issue() {
            // Monitoring on but no server yet, or automatic shutdown on with a number outside
            // its limits: open the card to fill it in.
            Some(_) => {
                self.fill(&c, password_set);
                self.result = None;
                self.editing = Some(if c.connection_issue().is_none() && c.shutdown.issue().is_some() {
                    Sect::Shutdown
                } else {
                    Sect::Conn
                });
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
        // The other dialogs keep what is saved. So do trust_fsd (set on the network protection
        // page) and on_link_loss (its own switch in the card) in this one.
        let mut shutdown = ShutdownPolicy {
            enabled: self.shutdown_on,
            ..self.view.as_ref().map(|v| v.config.shutdown).unwrap_or_default()
        };
        if self.editing == Some(Sect::Shutdown) {
            shutdown.action = self.action;
            for (field, n) in NUMBERS {
                let text = t(field);
                // Rust also takes "+50".
                let number = text.parse().ok().filter(|_| text.chars().all(digits));
                *n.of(&mut shutdown) = number.ok_or_else(|| number_issue(l, n))?;
            }
        }
        if let Some(n) = shutdown.out_of_range().filter(|_| shutdown.enabled) {
            return Err(number_issue(l, n));
        }
        let c = UpsConfig {
            enabled: self.enabled,
            host: t(Host),
            port: t(Port).parse().unwrap_or(0),
            ups_name: t(Name),
            username: t(User),
            poll_secs: t(Poll)
                .parse()
                .map_err(|_| tr(l, "輪詢間隔：1～60 秒", "Poll interval: 1–60 s").to_string())?,
            shutdown,
            self_test: nlm_core::ups::SelfTestSchedule {
                enabled: self.test_on,
                every_days: n(TestDays, tr(l, "測試間隔", "Test interval"))?,
                at_minute: parse_hhmm(&t(TestAt))
                    .ok_or_else(|| tr(l, "時間格式為 HH:MM", "Times are HH:MM").to_string())?,
                deep: self.test_deep,
            },
        };
        match c.issue() {
            Some(e) => Err(issue_text(l, e).into()),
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
                    self.fill(&v.config, v.status.password_set);
                }
                self.stale = false;
                self.load_failed = false;
                self.load_error.set(None, self.form.now());
                self.auto_retried = false;
                self.failure.read(self.form.now());
                self.record(&v.status);
                self.view = Some(*v);
            }
            UiEvent::UpsStatus(st) => {
                self.record(&st);
                if let Some(v) = &mut self.view {
                    v.status = *st;
                }
                // The service is talking again: read what could not be read.
                // Once only: a read that keeps failing is left to "read again".
                if self.settings_mode && self.load_failed && !self.auto_retried {
                    self.auto_retried = true;
                    self.load();
                }
            }
            UiEvent::UpsHistory(s, st) => {
                self.history = Some((s, st));
                self.history_error = None;
                // A new range: the lines drawn now rearrange into the new ones.
                if let Some(from) = self.morph_from.take() {
                    let now = self.form.clock.unwrap_or_else(std::time::Instant::now);
                    self.morph = Some((now, from));
                    self.form.busy_until = Some(now + std::time::Duration::from_millis(crate::form::MORPH_MS));
                }
            }
            // What was read before belongs to another range or time: not drawn under the reason.
            UiEvent::UpsHistoryFailed(e) => {
                self.history = None;
                self.history_error = Some(e);
                self.morph_from = None;
                self.morph = None;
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
                self.result = Some(r);
                // Also after a failure: a read that failed meanwhile was not noted.
                self.load();
            }
            UiEvent::Operated(o, r) if o == self.origin() => self.failure.answered(r, self.form.now()),
            UiEvent::NetworkApplied(o, r) if o == self.origin() && self.busy => {
                self.busy = false;
                if r.is_ok() {
                    self.editing = None;
                    self.form.refresh(UpsField::Password, "");
                }
                self.result = Some(r);
                self.load();
            }
            // A save ends with NetworkApplied and a calibration reset with its own answer,
            // on every path: an error meanwhile is another request's.
            UiEvent::Error(..) if self.busy => {}
            UiEvent::Error(Asked::Ups, e) if self.stale => {
                self.load_failed = true;
                self.load_error.set(Some(e), self.form.now());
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

    /// A period being marked on a chart is dropped: no zoom.
    fn page_cancel(&mut self) -> bool {
        self.form.grab.take().is_some() | self.select.take().is_some()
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
            UpsHit::CancelShutdown => self
                .cmds
                .push(UiCommand::Operate(self.origin(), Operation::CancelShutdown)),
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
            UpsHit::Reload => {
                if self.load_failed {
                    self.load();
                }
            }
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
            UpsHit::LinkLossOn => self.toggle_saved(|c| c.shutdown.on_link_loss = !c.shutdown.on_link_loss),
            UpsHit::SelfTestOn => self.toggle_saved(|c| c.self_test.enabled = !c.self_test.enabled),
            UpsHit::TestKind(deep) => self.test_deep = deep,
            UpsHit::Edit(sect) => {
                if !self.fresh() {
                    return;
                }
                if let Some(v) = self.view.clone() {
                    self.fill(&v.config, v.status.password_set);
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
            UpsHit::Save => {
                if self.fresh() {
                    match self.current() {
                        Ok(c) => self.save(c),
                        // Shown by the dialog as long as it applies.
                        Err(_) => self.result = None,
                    }
                }
            }
            UpsHit::Cancel => {
                if let Some(v) = self.view.clone() {
                    self.fill(&v.config, v.status.password_set);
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
            let action = Self::action_label(l, c.action);
            let text = |secs: u64| match (c.reason, l) {
                (CountdownReason::LowBattery, Lang::Zh) => format!("UPS 電量不足：{secs} 秒後{action}"),
                (CountdownReason::LowBattery, Lang::En) => format!("UPS battery low: {action} in {secs} s"),
                (CountdownReason::LowBattery, Lang::Ja) => format!("UPS 残量低下：{secs} 秒後に{action}"),
                (CountdownReason::LinkLost, Lang::Zh) => format!("停電期間失去 UPS 連線：{secs} 秒後{action}"),
                (CountdownReason::LinkLost, Lang::En) => {
                    format!("UPS connection lost during a power cut: {action} in {secs} s")
                }
                (CountdownReason::LinkLost, Lang::Ja) => {
                    format!("停電中に UPS との接続が失われました：{secs} 秒後に{action}")
                }
            };
            // A long line wraps and the card grows with it; sized for the longest countdown, so
            // nothing moves while it counts.
            let tw = cw - s(200);
            let lines = line_count(ms, &text(MAX_COUNTDOWN), Font::CardTitle, tw);
            let text = text(c.remaining_secs);
            let card = Rect::new(x, y, cw, s(64) + (lines - 1) * s(24));
            v.push(El::Card(card));
            let r = Rect::new(card.x + pad, card.y + s(20), tw, lines * s(24));
            v.push(if lines > 1 {
                El::Para(r, text, Font::CardTitle, Tone::Err)
            } else {
                El::Text(r, text, Font::CardTitle, Tone::Err)
            });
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
        // Under the countdown whose "cancel" failed (also when that countdown is over).
        let now = self.form.now();
        y = failure_row(&mut v, (x, y, cw), &self.failure, l, now, dpi, ms);
        y += self.failure.notice.part(s(8), now);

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
            // Counted from the history: unknown, not zero, when it could not be read.
            (
                tr(l, "停電次數", "Outages"),
                match self.history_error {
                    Some(_) => "—".into(),
                    None => stats.outages.to_string(),
                },
                format!(
                    "{} {}",
                    tr(l, "電池供電", "on battery"),
                    match self.history_error {
                        Some(_) => "—".into(),
                        None => duration(l, stats.on_battery_secs),
                    }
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
            } else if let Some(e) = &self.history_error {
                let text = match l {
                    Lang::Zh => format!("無法讀取歷史記錄：{e}"),
                    Lang::En => format!("Cannot read the history: {e}"),
                    Lang::Ja => format!("履歴を読み取れません：{e}"),
                };
                v.push(El::Center(area, text, Font::Caption, Tone::Err));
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
        let on = self.can_save();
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
            y = link_loss_row(
                &mut v,
                l,
                Rect::new(x, ry + s(6), cw, 0),
                saved.shutdown.on_link_loss,
                on && !self.busy,
                dpi,
                ms,
            );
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
                (
                    tr(l, "開始條件", "Starts when").to_string(),
                    test_charge_rule(l),
                    Tone::Primary,
                ),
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
        // recorded outage); cleared after a battery replacement.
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
            y = self.load_error_row(&mut v, (x, y, cw), dpi, ms);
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
                let label = tr(l, "使用直連 NAS 位址", "Use the direct-link NAS");
                let direct_w = bw(ms, label, dpi);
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
                    s(220).min(crate::form::box_beside(cw, direct_w, dpi)),
                    dpi,
                );
                let direct = self.view.as_ref().and_then(|v| v.reservations.first()).is_some();
                v.push(El::Button(
                    Rect::new(host.right() + s(8), ry, direct_w, s(32)),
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
                // Its place is kept, so that nothing moves while typing.
                let hint = tr(
                    l,
                    "尚未設定位址；之後設定位址時，需重新輸入密碼。",
                    "No address is set. When you set one later, enter the password again.",
                );
                let row = crate::form::message_row(x + pad, ry - s(16), cw - 2 * pad, hint, None, dpi, ms);
                if self.unaddressed() {
                    v.push(El::Para(row.text, hint.into(), Font::Caption, Tone::Caution));
                }
                ry = row.bottom + s(8);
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
                let wait = test_charge_wait(l);
                let lines = crate::form::para_lines(ms, &wait, Font::Caption, cw - 2 * pad);
                v.push(El::Para(
                    Rect::new(x + pad, ry, cw - 2 * pad, lines * s(18)),
                    wait,
                    Font::Caption,
                    Tone::Muted,
                ));
                ry += lines * s(18) + s(6);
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
        let on = self.can_save();
        let save = tr(l, "儲存", "Save");
        let cancel = tr(l, "取消", "Cancel");
        // The messages of this dialog are longer than the space beside the buttons: a line of
        // their own, always there, so that nothing moves while typing.
        let own_line = self.editing == Some(Sect::Shutdown);
        let note_y = y;
        let y = if own_line { y + s(26) } else { y };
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
            if own_line {
                Rect::new(x + pad, note_y, cw - 2 * pad, s(20))
            } else {
                Rect::new(x + pad, y + s(6), (save_r.x - x - pad - s(8)).max(0), s(20))
            },
            note,
            Font::Caption,
            tone,
        ));
        self.load_error_row(v, (x + pad, y + s(32), cw - 2 * pad), dpi, ms)
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The longest countdown the settings allow, in seconds (design §3.7).
pub(crate) const MAX_COUNTDOWN: u64 = *ShutdownNumber::DelaySecs.range().end() as u64;

/// The "shut down when the connection is lost" switch row of the automatic-shutdown card:
/// a seam, the name and its explanation (both wrap) on the left, the switch on the right.
/// `at` gives the card's left, the row's top and the card's width; returns the row's bottom.
fn link_loss_row(
    v: &mut Vec<El<UpsHit, UpsField>>,
    l: Lang,
    at: Rect,
    on: bool,
    enabled: bool,
    dpi: u32,
    ms: &dyn Measure,
) -> i32 {
    let s = |n| scale(n, dpi);
    let pad = s(m::CARD_PAD);
    let top = seam(v, at.x, at.y, at.w, dpi);
    let sw_x = crate::form::toggle_rect(at.x + at.w, 0, dpi).x;
    let tw = sw_x - s(12) - (at.x + pad);
    let name = tr(
        l,
        "失去 UPS 連線時也關機",
        "Also shut down when the UPS connection is lost",
    );
    let desc = tr(
        l,
        "停電期間失去連線滿 60 秒時開始倒數。僅網路中斷時也會關機。",
        "The countdown starts 60 seconds after the connection is lost during a power cut. The PC also shuts down when only the network fails.",
    );
    let mut y = top + s(10);
    for (text, font, tone, line) in [
        (name, Font::Body, Tone::Primary, s(20)),
        (desc, Font::Caption, Tone::Secondary, s(18)),
    ] {
        let lines = line_count(ms, text, font, tw);
        let r = Rect::new(at.x + pad, y, tw, lines * line + s(2));
        if font == Font::Body {
            crate::form::label(name, r);
        }
        v.push(if lines > 1 {
            El::Para(r, text.into(), font, tone)
        } else {
            El::Text(r, text.into(), font, tone)
        });
        y = r.bottom() + s(2);
    }
    let bottom = y + s(8);
    v.push(El::Toggle(
        crate::form::toggle_rect(at.x + at.w, header_mid(top, bottom), dpi),
        UpsHit::LinkLossOn,
        on,
        enabled,
    ));
    bottom
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::form::Hit;
    use nlm_core::ups::{Countdown, UpsValues};
    use nlm_fluent::frame::{ApproxMeasure, Frame};
    use nlm_fluent::theme::Theme;

    /// The CPU time this thread has used: other programs on a busy PC do not add to it, as they
    /// do to the elapsed time. Windows counts it in steps of about 16 ms.
    #[cfg(windows)]
    fn thread_time() -> std::time::Duration {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
        let [mut created, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: the pseudo handle of this thread, and four valid places to write to.
        unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut ended, &mut kernel, &mut user) }.unwrap();
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        std::time::Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    /// Elsewhere the elapsed time stands in for it.
    #[cfg(not(windows))]
    fn thread_time() -> std::time::Duration {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }

    /// A 30-day history (600 samples, as the service sends) with events: laying out and
    /// drawing the whole page stays quick (2026-12-17: 30 days was nearly unusable). In CPU
    /// time: by the clock this failed on a busy PC (T-022).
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
        let started = thread_time();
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
        let per_frame = (thread_time() - started) / 3;
        assert!(
            per_frame < std::time::Duration::from_millis(250),
            "{per_frame:?} of CPU time a frame (debug build)"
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
                    reason: Default::default(),
                    remaining_ms: 30_000,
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
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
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
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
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

    /// The card and its dialog say that a scheduled test waits for the charge, in every
    /// language and with the service's own numbers.
    #[test]
    fn the_scheduled_test_names_the_charge_it_waits_for() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 860);
        assert_eq!(nlm_core::ups::SELF_TEST_MIN_CHARGE, 90.0);
        assert_eq!(nlm_core::ups::SELF_TEST_GRACE_SECS, 6 * 3600);
        let cases = [
            (
                Lang::Zh,
                "電量達 90% 以上（不檢查從未回報電量的 UPS）",
                "電量低於 90%，或曾回報電量的 UPS 沒有回報時，延後開始；排定時間後 6 小時內未達 90% 時不執行，並記錄在事件紀錄。",
            ),
            (
                Lang::En,
                "Battery at 90% or more (not checked for a UPS that has never reported a charge)",
                "While the charge is below 90%, or missing from a UPS that has reported it before, the test is delayed. If the charge does not reach 90% within 6 hours of the scheduled time, the test is not run and the reason is recorded in Events.",
            ),
            (
                Lang::Ja,
                "バッテリー残量 90% 以上（残量を報告したことがない UPS では確認しません）",
                "残量が 90% 未満の場合、または残量を報告したことがある UPS が報告しない場合は、開始を延期します。予定時刻から 6 時間以内に 90% に達しない場合は実行せず、イベントログに記録します。",
            ),
        ];
        for (lang, card, dialog) in cases {
            let mut cfg = UpsConfig {
                enabled: true,
                host: "192.168.137.92".into(),
                ups_name: "qnapups".into(),
                ..Default::default()
            };
            cfg.self_test.enabled = true;
            let mut p = UpsPage::new(lang);
            p.connected = true;
            p.apply(UiEvent::Ups(Box::new(UpsView {
                config: cfg.clone(),
                status: UpsStatus::default(),
                host: "192.168.137.1".parse().unwrap(),
                reservations: Vec::new(),
            })));
            let (els, _) = p.build_settings(panel, 96, &m);
            let all = texts(&els);
            assert!(all.iter().any(|t| t.contains(card)), "{lang:?}: {all:?}");
            // For the quick and the full test alike.
            for deep in [false, true] {
                p.click(UpsHit::Edit(Sect::SelfTest));
                p.click(UpsHit::TestKind(deep));
                let all = texts(&p.edit_dialog(panel, 96, &m).unwrap());
                assert!(all.iter().any(|t| t.contains(dialog)), "{lang:?} {deep}: {all:?}");
            }
        }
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
        learned.learn(1_700_212_065, 600.0);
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

    /// The "lost connection" switch: in the automatic-shutdown card only while that is on,
    /// changes `on_link_loss` alone, and never overlaps its wrapped text.
    #[test]
    fn link_loss_switch() {
        let m = ApproxMeasure { dpi: 96 };
        let mut cfg = UpsConfig {
            enabled: true,
            host: "192.168.137.92".into(),
            ups_name: "qnapups".into(),
            ..Default::default()
        };
        cfg.shutdown.enabled = true;
        cfg.shutdown.trust_fsd = true;
        cfg.shutdown.delay_secs = 45;
        let view = |c: &UpsConfig| {
            UiEvent::Ups(Box::new(UpsView {
                config: c.clone(),
                status: UpsStatus {
                    password_set: true,
                    ..Default::default()
                },
                host: "192.168.137.1".parse().unwrap(),
                reservations: Vec::new(),
            }))
        };
        let switch = |els: &[El<UpsHit, UpsField>]| {
            els.iter().find_map(|e| match e {
                El::Toggle(r, UpsHit::LinkLossOn, on, enabled) => Some((*r, *on, *enabled)),
                _ => None,
            })
        };
        let mut p = page();
        for (lang, name, desc) in [
            (
                Lang::Zh,
                "失去 UPS 連線時也關機",
                "停電期間失去連線滿 60 秒時開始倒數。僅網路中斷時也會關機。",
            ),
            (
                Lang::En,
                "Also shut down when the UPS connection is lost",
                "The countdown starts 60 seconds after the connection is lost during a power cut. The PC also shuts down when only the network fails.",
            ),
            (
                Lang::Ja,
                "UPS との接続が失われた場合もシャットダウン",
                "停電中に接続が 60 秒間失われるとカウントダウンを開始します。ネットワークの切断だけでもシャットダウンします。",
            ),
        ] {
            p.lang = lang;
            p.apply(view(&cfg));
            for width in [360, 945] {
                let panel = Rect::new(60, 0, width, 900);
                let (els, _) = p.build_settings(panel, 96, &m);
                let (sw, on, enabled) = switch(&els).expect("the switch");
                assert!(on && enabled);
                let text = |want: &str| {
                    els.iter()
                        .find_map(|e| match e {
                            El::Text(r, t, font, _) | El::Para(r, t, font, _) if t == want => {
                                Some((*r, *font, matches!(e, El::Para(..))))
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("{want}"))
                };
                for want in [name, desc] {
                    let (r, font, wraps) = text(want);
                    assert!(r.right() <= sw.x - 12, "{want} under the switch at {width}");
                    let lines = crate::form::para_lines(&m, want, font, r.w);
                    if m.text_width(want, font) > r.w {
                        assert!(wraps && r.h >= lines * 18, "{want} must wrap at {width}");
                    }
                }
                let (name_r, desc_r) = (text(name).0, text(desc).0);
                assert!(name_r.bottom() <= desc_r.y);
                // Inside the shutdown card.
                let card = els
                    .iter()
                    .find_map(|e| match e {
                        El::Card(c) if c.contains(sw.x, sw.y) => Some(*c),
                        _ => None,
                    })
                    .expect("a card around the switch");
                assert!(card.bottom() >= desc_r.bottom());
                assert!(els.iter().any(|e| matches!(
                    e,
                    El::Subtle(r, UpsHit::Edit(Sect::Shutdown), ..) if card.contains(r.x, r.y)
                )));
            }
        }
        // A click saves the same configuration with only this setting flipped.
        for saved in [true, false] {
            cfg.shutdown.on_link_loss = saved;
            p.busy = false;
            p.apply(view(&cfg));
            p.click(UpsHit::LinkLossOn);
            let mut want = cfg.clone();
            want.shutdown.on_link_loss = !saved;
            match p.cmds.last().cloned() {
                Some(UiCommand::ApplyConfig(_, c)) => assert_eq!(
                    *c,
                    ConfigChange::Ups {
                        ups: want,
                        password: None
                    }
                ),
                other => panic!("{other:?}"),
            }
            // Busy: disabled. Failed: the switch shows the service's value again.
            let panel = Rect::new(195, 0, 945, 900);
            assert!(!switch(&p.build_settings(panel, 96, &m).0).unwrap().2);
            p.apply(UiEvent::NetworkApplied(p.origin(), Err("no".into())));
            assert!(
                matches!(p.cmds.last(), Some(UiCommand::LoadUps(_))),
                "read again after a failure"
            );
            assert_eq!(switch(&p.build_settings(panel, 96, &m).0).unwrap().1, saved);
            p.apply(view(&cfg));
            let (_, on, enabled) = switch(&p.build_settings(panel, 96, &m).0).unwrap();
            assert!(on == saved && enabled);
        }
        cfg.shutdown.enabled = false;
        p.apply(view(&cfg));
        assert!(switch(&p.build_settings(Rect::new(195, 0, 945, 900), 96, &m).0).is_none());
    }

    /// Saving from the edit dialog keeps a saved `on_link_loss`.
    #[test]
    fn saving_keeps_the_link_loss_setting() {
        let mut p = page();
        for saved in [false, true] {
            p.view.as_mut().unwrap().config.shutdown.on_link_loss = saved;
            assert_eq!(p.current().unwrap().shutdown.on_link_loss, saved);
        }
    }

    /// The countdown card says why it counts; a lost connection is never "battery low".
    #[test]
    fn countdown_card_names_the_reason() {
        use nlm_core::ups::CountdownReason::{LinkLost, LowBattery};
        let m = ApproxMeasure { dpi: 96 };
        let mut p = page();
        for (lang, reason, want) in [
            (Lang::Zh, LowBattery, "UPS 電量不足：30 秒後關機"),
            (Lang::En, LowBattery, "UPS battery low: Shut down in 30 s"),
            (Lang::Ja, LowBattery, "UPS 残量低下：30 秒後にシャットダウン"),
            (Lang::Zh, LinkLost, "停電期間失去 UPS 連線：30 秒後關機"),
            (
                Lang::En,
                LinkLost,
                "UPS connection lost during a power cut: Shut down in 30 s",
            ),
            (
                Lang::Ja,
                LinkLost,
                "停電中に UPS との接続が失われました：30 秒後にシャットダウン",
            ),
        ] {
            p.lang = lang;
            p.view.as_mut().unwrap().status.countdown.as_mut().unwrap().reason = reason;
            for width in [420, 945] {
                let (els, _) = p.build(Rect::new(195, 0, width, 700), 96, &m);
                let (r, font) = els
                    .iter()
                    .find_map(|e| match e {
                        El::Text(r, t, font, _) | El::Para(r, t, font, _) if t == want => Some((*r, *font)),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("{want}"));
                let card = els
                    .iter()
                    .find_map(|e| match e {
                        El::Card(c) if c.contains(r.x, r.y) => Some(*c),
                        _ => None,
                    })
                    .unwrap();
                let longest = want.replace("30", "3600");
                let lines = line_count(&m, &longest, font, r.w);
                assert!(card.bottom() >= r.y + lines * 24, "{want} at {width}");
                assert_eq!(
                    lines > 1,
                    els.iter().any(|e| matches!(e, El::Para(_, t, ..) if t == want)),
                    "{want} wraps at {width}"
                );
            }
        }
    }

    fn settings_view(password_set: bool) -> (UpsConfig, UiEvent) {
        let mut cfg = UpsConfig {
            enabled: true,
            host: "192.168.137.92".into(),
            ups_name: "qnapups".into(),
            ..Default::default()
        };
        cfg.shutdown.enabled = true;
        let ev = view_of(&cfg, password_set);
        (cfg, ev)
    }

    fn view_of(cfg: &UpsConfig, password_set: bool) -> UiEvent {
        UiEvent::Ups(Box::new(UpsView {
            config: cfg.clone(),
            status: UpsStatus {
                password_set,
                ..Default::default()
            },
            host: "192.168.137.1".parse().unwrap(),
            reservations: Vec::new(),
        }))
    }

    /// The password the last command would store (the outer None: keep what is stored).
    fn sent_password(p: &UpsPage) -> Option<Option<String>> {
        match p.cmds.last() {
            Some(UiCommand::ApplyConfig(_, c)) => match &**c {
                ConfigChange::Ups { password, .. } => password.clone(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    /// Only the connection dialog stores a password: no switch and no other dialog may
    /// overwrite the stored one with what happens to be in the box.
    #[test]
    fn only_the_connection_dialog_sends_the_password() {
        for password_set in [true, false] {
            for hit in [
                UpsHit::Enabled,
                UpsHit::ShutdownOn,
                UpsHit::LinkLossOn,
                UpsHit::SelfTestOn,
            ] {
                // The first load of a fresh page.
                let mut p = UpsPage::settings(Lang::Zh);
                p.connected = true;
                p.apply(settings_view(password_set).1);
                assert_eq!(p.form.text(UpsField::Password).is_empty(), password_set);
                p.click(hit);
                assert_eq!(sent_password(&p), None, "{hit:?} {password_set}");
            }
            for sect in [Sect::Shutdown, Sect::SelfTest] {
                let mut p = UpsPage::settings(Lang::Zh);
                p.connected = true;
                p.apply(settings_view(password_set).1);
                p.click(UpsHit::Edit(sect));
                p.click(UpsHit::Save);
                assert_eq!(sent_password(&p), None, "{sect:?} {password_set}");
            }
        }
        let connection = |password_set: bool, typed: Option<&str>| {
            let mut p = UpsPage::settings(Lang::Zh);
            p.connected = true;
            p.apply(settings_view(password_set).1);
            p.click(UpsHit::Edit(Sect::Conn));
            if let Some(t) = typed {
                p.form.refresh(UpsField::Password, t);
            }
            p.click(UpsHit::Save);
            sent_password(&p)
        };
        assert_eq!(connection(true, None), None);
        assert_eq!(connection(true, Some("new")), Some(Some("new".into())));
        // Nothing stored yet: QNAP's default is offered, and stored with the connection.
        assert_eq!(connection(false, None), Some(Some(QNAP_PASSWORD.into())));
    }

    /// A password without a server: the dialog says it must be entered again with one. The
    /// line has its place whether shown or not, stays inside the dialog, and is in the user's
    /// language.
    #[test]
    fn a_password_without_a_server_is_explained() {
        use UpsField::{Host, Password};
        for (lang, want) in [
            (Lang::Zh, "尚未設定位址；之後設定位址時，需重新輸入密碼。"),
            (
                Lang::En,
                "No address is set. When you set one later, enter the password again.",
            ),
            (
                Lang::Ja,
                "アドレスが未設定です。後でアドレスを設定するときに、パスワードを再入力してください。",
            ),
        ] {
            // The usual window and the narrowest one.
            for (width, dpi) in [(945, 96), (685, 96), (685 * 3 / 2, 144)] {
                let m = ApproxMeasure { dpi };
                let panel = Rect::new(195, 0, width, 900 * dpi as i32 / 96);
                // The line, and the place of everything else.
                let look = |p: &UpsPage| {
                    let mut els = p.modal(panel, dpi, &m).unwrap();
                    let El::Dialog(dialog) = els[0] else { panic!() };
                    let at = els.iter().position(|e| matches!(e, El::Para(_, t, ..) if t == want));
                    let hint = at.map(|i| els.remove(i));
                    if let Some(El::Para(r, t, font, _)) = &hint {
                        assert!(r.x > dialog.x && r.right() < dialog.right() && r.bottom() < dialog.bottom());
                        assert!(m.text_width(t, *font) <= r.w * (r.h / scale(18, dpi)), "{t}: {r:?}");
                        // Between the password box and the next row.
                        let overlaps = |o: &Rect| o.y < r.bottom() && r.y < o.bottom();
                        let boxes = els.iter().filter_map(|e| match e {
                            El::Input(o, ..) | El::Toggle(o, ..) | El::Button(o, ..) => Some(o),
                            _ => None,
                        });
                        assert!(!boxes.into_iter().any(overlaps), "{r:?}");
                    }
                    let places: Vec<Rect> = els
                        .iter()
                        .filter_map(|e| match e {
                            El::Dialog(r) | El::Input(r, ..) | El::Toggle(r, ..) | El::Button(r, ..) => Some(*r),
                            _ => None,
                        })
                        .collect();
                    (hint.is_some(), places)
                };
                let open = |stored: bool| {
                    let mut p = UpsPage::settings(lang);
                    p.connected = true;
                    p.apply(view_of(&UpsConfig::default(), stored));
                    p.click(UpsHit::Edit(Sect::Conn));
                    p
                };
                // Stored, or only in the box (QNAP's is offered while none is stored).
                let (shown, places) = look(&open(true));
                assert!(shown);
                let mut p = open(false);
                assert_eq!(look(&p), (true, places.clone()));
                p.form.refresh(Password, "");
                assert_eq!(look(&p), (false, places.clone()), "nothing entered");
                p.form.refresh(Password, "typed");
                assert_eq!(look(&p), (true, places.clone()));
                p.form.refresh(Host, "192.168.137.92");
                assert_eq!(look(&p), (false, places.clone()));
                p.form.refresh(Host, "  ");
                assert_eq!(look(&p), (true, places.clone()), "blank is no address");
                p.click(UpsHit::Cancel);
                p.click(UpsHit::Edit(Sect::Shutdown));
                assert!(!look(&p).0, "only the connection dialog");
            }
        }
    }

    /// Between asking for the settings and getting them, nothing is saved from the old copy.
    #[test]
    fn nothing_is_saved_from_a_copy_being_reloaded() {
        let applies = |p: &UpsPage| {
            p.cmds
                .iter()
                .filter(|c| matches!(c, UiCommand::ApplyConfig(..)))
                .count()
        };
        let loads = |p: &UpsPage| p.cmds.iter().filter(|c| matches!(c, UiCommand::LoadUps(_))).count();
        let (mut cfg, ev) = settings_view(true);
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(ev);
        // Saved, not read back yet: a second switch would undo the first.
        p.click(UpsHit::LinkLossOn);
        p.apply(UiEvent::NetworkApplied(p.origin(), Ok(Vec::new())));
        for hit in [UpsHit::ShutdownOn, UpsHit::Enabled, UpsHit::SelfTestOn] {
            p.click(hit);
        }
        p.click(UpsHit::Edit(Sect::Shutdown));
        assert_eq!((applies(&p), p.editing), (1, None));
        cfg.shutdown.on_link_loss = false;
        p.apply(view_of(&cfg, true));
        p.click(UpsHit::ShutdownOn);
        assert_eq!(applies(&p), 2);
        // Entering the page with a copy from before (trust_fsd changed elsewhere since).
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(view_of(&cfg, true));
        p.load();
        p.click(UpsHit::LinkLossOn);
        p.click(UpsHit::Edit(Sect::Shutdown));
        assert_eq!((applies(&p), p.editing), (0, None));
        cfg.shutdown.trust_fsd = true;
        p.apply(view_of(&cfg, true));
        p.click(UpsHit::LinkLossOn);
        match p.cmds.last() {
            Some(UiCommand::ApplyConfig(_, c)) => match &**c {
                ConfigChange::Ups { ups, .. } => assert!(ups.shutdown.trust_fsd),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        // The read fails: still nothing is saved; "read again" asks once more.
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(view_of(&cfg, true));
        p.load();
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        let before = loads(&p);
        p.click(UpsHit::ShutdownOn);
        assert_eq!((applies(&p), loads(&p)), (0, before));
        p.click(UpsHit::Reload);
        p.click(UpsHit::Reload);
        assert_eq!(loads(&p), before + 1);
        p.apply(view_of(&cfg, true));
        p.click(UpsHit::ShutdownOn);
        assert_eq!(applies(&p), 1);
        // A status pushed by the service (it is back) reads again by itself, once.
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(view_of(&cfg, true));
        p.load();
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        let before = loads(&p);
        p.apply(UiEvent::UpsStatus(Box::default()));
        p.apply(UiEvent::UpsStatus(Box::default()));
        assert_eq!(loads(&p), before + 1);
    }

    /// The countdown card keeps one height while the seconds count down, a wrapped one
    /// pushes what follows down, and "cancel" stays where it can be clicked.
    #[test]
    fn countdown_card_height_and_cancel() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = page();
        for lang in [Lang::Zh, Lang::En, Lang::Ja] {
            p.lang = lang;
            p.view.as_mut().unwrap().status.countdown.as_mut().unwrap().reason =
                nlm_core::ups::CountdownReason::LinkLost;
            for width in 420..=945 {
                let panel = Rect::new(195, 0, width, 700);
                let heights: Vec<(i32, i32)> = [3600, 100, 10, 9]
                    .into_iter()
                    .map(|secs| {
                        p.view
                            .as_mut()
                            .unwrap()
                            .status
                            .countdown
                            .as_mut()
                            .unwrap()
                            .remaining_secs = secs;
                        let (els, h) = p.build(panel, 96, &m);
                        let card = els
                            .iter()
                            .find_map(|e| match e {
                                El::Card(c) => Some(c.h),
                                _ => None,
                            })
                            .unwrap();
                        (card, h)
                    })
                    .collect();
                assert!(heights.windows(2).all(|w| w[0] == w[1]), "{width}: {heights:?}");
                let (els, total) = p.build(panel, 96, &m);
                let cards: Vec<Rect> = els
                    .iter()
                    .filter_map(|e| match e {
                        El::Card(c) => Some(*c),
                        _ => None,
                    })
                    .collect();
                assert_eq!(cards[1].y, cards[0].bottom() + 8, "{width}");
                let tall = cards[0].h - 64;
                let mut idle = page();
                idle.lang = lang;
                idle.view.as_mut().unwrap().status.countdown = None;
                let (_, without) = idle.build(panel, 96, &m);
                assert_eq!(total, without + 64 + tall + 8, "{width}");
                let cancel = els
                    .iter()
                    .find_map(|e| match e {
                        El::Button(r, UpsHit::CancelShutdown, ..) => Some(*r),
                        _ => None,
                    })
                    .unwrap();
                assert!(cards[0].contains(cancel.x, cancel.y));
                assert_eq!(
                    p.page_hit(cancel.x + 5, cancel.y + 5, panel, 96, &m),
                    Some(Hit::Do(UpsHit::CancelShutdown))
                );
            }
        }
    }

    /// Text that fits on one line is one line (no spare-margin wrapping), and a wrapped
    /// switch row pushes the next card down.
    #[test]
    fn link_loss_row_wraps_only_when_needed() {
        let m = ApproxMeasure { dpi: 96 };
        let mut heights = Vec::new();
        for lang in [Lang::Zh, Lang::En, Lang::Ja] {
            for width in (360..=1200).step_by(3) {
                let mut p = UpsPage::settings(lang);
                p.connected = true;
                p.apply(settings_view(true).1);
                let panel = Rect::new(60, 0, width, 900);
                let (els, total) = p.build_settings(panel, 96, &m);
                for e in &els {
                    if let El::Para(r, t, font, _) = e {
                        assert!(m.text_width(t, *font) > r.w, "{t} fits at {width}");
                    }
                }
                let sw = els
                    .iter()
                    .find_map(|e| match e {
                        El::Toggle(r, UpsHit::LinkLossOn, ..) => Some(*r),
                        _ => None,
                    })
                    .unwrap();
                let cards: Vec<Rect> = els
                    .iter()
                    .filter_map(|e| match e {
                        El::Card(c) => Some(*c),
                        _ => None,
                    })
                    .collect();
                let i = cards.iter().position(|c| c.contains(sw.x, sw.y)).unwrap();
                let gap = scale(m::CARD_GAP, 96).max(12);
                assert_eq!(cards[i + 1].y, cards[i].bottom() + gap, "{width}");
                heights.push((lang, width, cards[i].h, total - cards[i].h));
            }
            // Wrapping changes the card's height only; the rest of the page moves with it.
            let this: Vec<_> = heights.iter().filter(|h| h.0 == lang).collect();
            assert!(this.first().unwrap().2 >= this.last().unwrap().2);
        }
    }

    /// A failed read is said so on the page with a "read again" button; what saves is greyed
    /// until a read succeeds. A normal reload changes nothing visible.
    #[test]
    fn a_failed_read_is_shown_and_can_be_retried() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 900);
        let message = |els: &[El<UpsHit, UpsField>], want: &str| {
            els.iter()
                .any(|e| matches!(e, El::Text(_, t, ..) | El::Para(_, t, ..) if t == want))
        };
        let retry = |els: &[El<UpsHit, UpsField>]| {
            els.iter().find_map(|e| match e {
                El::Subtle(r, UpsHit::Reload, label, on) => Some((*r, label.clone(), *on)),
                _ => None,
            })
        };
        // The enabled state of everything that saves.
        let saving = |els: &[El<UpsHit, UpsField>]| -> Vec<bool> {
            els.iter()
                .filter_map(|e| match e {
                    El::Toggle(_, _, _, on) => Some(*on),
                    El::Subtle(_, UpsHit::Edit(_), _, on) => Some(*on),
                    El::Confirm(_, UpsHit::Save, _, _, on) => Some(*on),
                    _ => None,
                })
                .collect()
        };
        let loads = |p: &UpsPage| p.cmds.iter().filter(|c| matches!(c, UiCommand::LoadUps(_))).count();
        for (lang, want, button) in [
            (Lang::Zh, "無法讀取 UPS 設定：pipe", "重新讀取"),
            (Lang::En, "Cannot read the UPS settings: pipe", "Read again"),
            (Lang::Ja, "UPS の設定を読み取れません：pipe", "再読み込み"),
        ] {
            // The very first read fails: there is nothing to show but the message.
            let mut p = UpsPage::settings(lang);
            p.connected = true;
            p.load();
            p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
            let els = p.build_settings(panel, 96, &m).0;
            assert!(message(&els, want), "{want}");
            let (r, label, on) = retry(&els).expect("a retry button");
            assert!((label.as_str(), on) == (button, true));
            assert_eq!(
                p.page_hit(r.x + 3, r.y + 3, panel, 96, &m),
                Some(Hit::Do(UpsHit::Reload))
            );
            p.click(UpsHit::Reload);
            assert_eq!(loads(&p), 2);
            // Asked: the button waits, the message stays until the answer.
            let els = p.build_settings(panel, 96, &m).0;
            assert!(message(&els, want) && !retry(&els).unwrap().2);
            p.apply(settings_view(true).1);
            let els = p.build_settings(panel, 96, &m).0;
            assert!(!message(&els, want) && retry(&els).is_none());
            assert!(saving(&els).iter().all(|on| *on));
            // A normal reload looks the same as before.
            p.load();
            let els = p.build_settings(panel, 96, &m).0;
            assert!(saving(&els).iter().all(|on| *on) && retry(&els).is_none());
            // With settings on the page, a failed reload greys what would save them.
            p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
            let els = p.build_settings(panel, 96, &m).0;
            assert_eq!(saving(&els), [false; 6]);
            // Not connected: the button cannot be used.
            p.connected = false;
            assert!(!retry(&p.build_settings(panel, 96, &m).0).unwrap().2);
        }
        // In an open dialog (a save failed, then the read after it): the same there.
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(settings_view(true).1);
        p.click(UpsHit::Edit(Sect::Shutdown));
        p.click(UpsHit::Save);
        p.apply(UiEvent::NetworkApplied(p.origin(), Err("no".into())));
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        let els = p.edit_dialog(panel, 96, &m).unwrap();
        assert!(message(&els, "無法讀取 UPS 設定：pipe"));
        assert!(retry(&els).unwrap().2);
        assert_eq!(saving(&els), [false]);
    }

    /// After a failed save the dialog keeps what was typed and saves again only from the
    /// settings read after it.
    #[test]
    fn saving_again_waits_for_the_read() {
        let applies = |p: &UpsPage| {
            p.cmds
                .iter()
                .filter(|c| matches!(c, UiCommand::ApplyConfig(..)))
                .count()
        };
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(settings_view(true).1);
        p.click(UpsHit::Edit(Sect::Shutdown));
        p.form.refresh(UpsField::Delay, "77");
        p.click(UpsHit::Save);
        p.apply(UiEvent::NetworkApplied(p.origin(), Err("no".into())));
        p.click(UpsHit::Save);
        assert_eq!(applies(&p), 1);
        p.apply(settings_view(true).1);
        assert_eq!(p.form.text(UpsField::Delay), "77");
        p.click(UpsHit::Save);
        assert_eq!(applies(&p), 2);
    }

    /// (box, the limits, beyond them, the message in Chinese, English and Japanese)
    type Case = (UpsField, [&'static str; 2], [&'static str; 2], [&'static str; 3]);

    /// The three numbers of the automatic shutdown.
    const CASES: [Case; 3] = [
        (
            UpsField::Battery,
            ["1", "100"],
            ["0", "101"],
            [
                "電量低於：允許範圍為 1～100 %",
                "Charge below: allowed range 1–100 %",
                "残量がこれ未満：指定できる範囲は 1～100 %",
            ],
        ),
        (
            UpsField::Runtime,
            ["30", "7200"],
            ["29", "7201"],
            [
                "剩餘時間低於：允許範圍為 30～7200 秒",
                "Runtime below: allowed range 30–7200 s",
                "残り時間がこれ未満：指定できる範囲は 30～7200 秒",
            ],
        ),
        (
            UpsField::Delay,
            ["10", "3600"],
            ["9", "3601"],
            [
                "倒數：允許範圍為 10～3600 秒",
                "Countdown: allowed range 10–3600 s",
                "カウントダウン：指定できる範囲は 10～3600 秒",
            ],
        ),
    ];

    /// The dialog names the box and its limits in the language of the program, in full, and
    /// saves nothing, whatever was typed or pasted.
    #[test]
    fn shutdown_numbers_outside_the_limits_are_refused() {
        let odd = [
            "",
            "   ",
            "abc",
            "-5",
            "1.5",
            "50%",
            "５０",
            "5 0",
            "4294967296",
            "99999999999999999999",
            "10000",
        ];
        for (i, l) in [Lang::Zh, Lang::En, Lang::Ja].into_iter().enumerate() {
            for (field, limits, beyond, text) in CASES {
                let open = || {
                    let mut p = UpsPage::settings(l);
                    p.connected = true;
                    p.apply(settings_view(true).1);
                    p.cmds.clear();
                    p.click(UpsHit::Edit(Sect::Shutdown));
                    p
                };
                let typed = |value: &str| {
                    let mut p = open();
                    let input = p.form.inputs.get_mut(&field).unwrap();
                    input.set_text("");
                    input.key(&ti::Key::Paste(value.into()));
                    p
                };
                for bad in odd.into_iter().chain(beyond) {
                    let mut p = typed(bad);
                    p.click(UpsHit::Save);
                    assert!(p.cmds.is_empty(), "{field:?} {bad:?}");
                    // It fits, also in a narrow window and enlarged.
                    for (w, dpi) in [(945, 96), (600, 96), (945, 144)] {
                        let m = ApproxMeasure { dpi };
                        let els = p.modal(Rect::new(195, 0, w, 900), dpi, &m).unwrap();
                        let r = els
                            .iter()
                            .find_map(|e| match e {
                                El::Text(r, t, ..) if t == text[i] => Some(*r),
                                _ => None,
                            })
                            .expect("shown");
                        assert!(m.text_width(text[i], Font::Caption) <= r.w, "{l:?} {field:?} {w} {dpi}");
                    }
                }
                for good in limits {
                    let mut p = typed(good);
                    p.click(UpsHit::Save);
                    assert!(
                        matches!(p.cmds.last(), Some(UiCommand::ApplyConfig(..))),
                        "{field:?} {good}"
                    );
                }
            }
        }
    }

    /// Digits only, and any number of zeros in front.
    #[test]
    fn how_shutdown_numbers_are_written() {
        for (field, limits, _, text) in CASES {
            let save = |value: String| {
                let mut p = UpsPage::settings(Lang::Zh);
                p.connected = true;
                p.apply(settings_view(true).1);
                p.cmds.clear();
                p.click(UpsHit::Edit(Sect::Shutdown));
                p.form.refresh(field, &value);
                p.click(UpsHit::Save);
                p
            };
            let p = save(format!("000{}", limits[1]));
            let Some(UiCommand::ApplyConfig(_, c)) = p.cmds.last() else {
                panic!("{field:?}: {:?}", p.result)
            };
            let ConfigChange::Ups { ups, .. } = &**c else {
                panic!("{c:?}")
            };
            let n = NUMBERS.iter().find(|n| n.0 == field).unwrap().1;
            assert_eq!(n.of(&mut ups.shutdown.clone()).to_string(), limits[1]);
            let p = save(format!("+{}", limits[1]));
            assert!(p.cmds.is_empty(), "{field:?}");
            assert!(notes(&p).contains(&text[0].to_string()), "{field:?}");
        }
    }

    /// The error texts the dialog shows.
    fn notes(p: &UpsPage) -> Vec<String> {
        let m = ApproxMeasure { dpi: 96 };
        let els = p.modal(Rect::new(195, 0, 945, 900), 96, &m).unwrap();
        els.iter()
            .filter_map(|e| match e {
                El::Text(_, t, _, Tone::Err) if !t.is_empty() => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    /// The message follows the boxes, also after a refused save: corrected, it is gone. The
    /// result of a save stays until the next one.
    #[test]
    fn a_corrected_number_has_no_message() {
        for (field, limits, beyond, text) in CASES {
            let mut p = UpsPage::settings(Lang::Zh);
            p.connected = true;
            p.apply(settings_view(true).1);
            p.click(UpsHit::Edit(Sect::Shutdown));
            assert!(notes(&p).is_empty());
            for wrong in beyond {
                p.form.refresh(field, wrong);
                assert_eq!(notes(&p), [text[0]], "{field:?} before saving");
                p.click(UpsHit::Save);
                assert_eq!(notes(&p), [text[0]], "{field:?}");
                p.form.refresh(field, limits[0]);
                assert!(notes(&p).is_empty(), "{field:?}: {:?}", notes(&p));
            }
            p.click(UpsHit::Save);
            p.apply(UiEvent::NetworkApplied(p.origin(), Err("已取消".into())));
            assert_eq!(notes(&p), ["已取消"]);
            p.form.refresh(field, limits[1]);
            assert_eq!(notes(&p), ["已取消"], "{field:?}: typing does not hide it");
        }
    }

    /// The connection dialog in the smallest and the usual window: the boxes and buttons stay
    /// inside, and the message beside the buttons is translated and fits.
    #[test]
    fn the_connection_dialog_fits_the_window() {
        let m = ApproxMeasure { dpi: 96 };
        let panels = [Rect::new(228, 44, 643, 567), Rect::new(228, 44, 903, 857)];
        for (l, panel) in [Lang::Zh, Lang::En, Lang::Ja]
            .into_iter()
            .flat_map(|l| panels.map(|p| (l, p)))
        {
            for (field, bad) in [
                (UpsField::Host, ""),
                (UpsField::Port, "0"),
                (UpsField::Name, "a b"),
                (UpsField::Poll, "61"),
                (UpsField::Poll, "x"),
            ] {
                let mut p = {
                    let mut p = UpsPage::settings(l);
                    p.connected = true;
                    p.apply(settings_view(true).1);
                    p
                };
                p.click(UpsHit::Edit(Sect::Conn));
                p.form.refresh(field, bad);
                let e = p.current().unwrap_err();
                assert!(!e.starts_with("UPS:"), "{l:?} {field:?}: {e}");
                let els = p.edit_dialog(panel, 96, &m).unwrap();
                let El::Dialog(d) = els[0] else { panic!() };
                for el in &els {
                    if let El::Input(r, ..) | El::Button(r, ..) | El::Confirm(r, ..) = el {
                        assert!(r.x >= d.x + 14 && r.right() <= d.right() - 14, "{l:?}: {r:?} in {d:?}");
                    }
                }
                let r = els
                    .iter()
                    .find_map(|el| match el {
                        El::Text(r, t, _, Tone::Err) if *t == e => Some(*r),
                        _ => None,
                    })
                    .unwrap();
                assert!(m.text_width(&e, Font::Caption) <= r.w, "{l:?} {field:?}: {e}");
            }
        }
    }

    /// With room for both, the address box keeps its width.
    #[test]
    fn the_address_box_keeps_its_width() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = {
            let mut p = UpsPage::settings(Lang::Zh);
            p.connected = true;
            p.apply(settings_view(true).1);
            p
        };
        p.click(UpsHit::Edit(Sect::Conn));
        let els = p.edit_dialog(Rect::new(228, 44, 903, 857), 96, &m).unwrap();
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Input(r, UpsField::Host, _) if r.w == 220)));
    }

    /// The message does not move the boxes while typing.
    #[test]
    fn the_shutdown_dialog_keeps_its_size() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(settings_view(true).1);
        p.click(UpsHit::Edit(Sect::Shutdown));
        let place = |p: &UpsPage| match p.modal(Rect::new(195, 0, 945, 900), 96, &m).unwrap()[0] {
            El::Dialog(r) => r,
            _ => panic!(),
        };
        let before = place(&p);
        p.form.refresh(UpsField::Delay, "");
        assert_eq!(place(&p), before);
    }

    /// Numbers stored while the automatic shutdown was off: switching it on opens the dialog
    /// with the message instead of saving. Everything else saves them as they are.
    #[test]
    fn switching_on_with_numbers_outside_the_limits() {
        for monitoring in [true, false] {
            let (mut cfg, _) = settings_view(true);
            cfg.enabled = monitoring;
            cfg.shutdown = ShutdownPolicy {
                enabled: false,
                battery_percent: 1000,
                runtime_secs: 1_000_000,
                delay_secs: 36_000,
                trust_fsd: true,
                ..Default::default()
            };
            let open = || {
                let mut p = UpsPage::settings(Lang::Zh);
                p.connected = true;
                p.apply(view_of(&cfg, true));
                p.cmds.clear();
                p
            };
            let mut p = open();
            p.click(UpsHit::ShutdownOn);
            assert_eq!(p.editing, Some(Sect::Shutdown));
            assert!(p.cmds.is_empty());
            // As stored, not cut to something that would pass.
            assert_eq!(p.form.text(UpsField::Delay), "36000");
            assert_eq!(p.current().unwrap_err(), CASES[0].3[0]);
            for (field, limits, ..) in CASES {
                p.form.refresh(field, limits[1]);
            }
            p.click(UpsHit::Save);
            let sent = |p: &UpsPage| match p.cmds.last() {
                Some(UiCommand::ApplyConfig(_, c)) => match &**c {
                    ConfigChange::Ups { ups, .. } => ups.clone(),
                    other => panic!("{other:?}"),
                },
                other => panic!("{other:?}"),
            };
            let s = sent(&p).shutdown;
            assert!(s.enabled && s.trust_fsd);
            assert_eq!((s.battery_percent, s.runtime_secs, s.delay_secs), (100, 7200, 3600));
            // Cancelled: the switch is off again, and nothing was sent.
            let mut p = open();
            p.click(UpsHit::ShutdownOn);
            p.click(UpsHit::Cancel);
            assert!(p.cmds.is_empty() && p.editing.is_none() && !p.shutdown_on);
            // Other switches and dialogs do not mind, and do not change them.
            let mut p = open();
            p.click(UpsHit::LinkLossOn);
            assert_eq!(sent(&p).shutdown.delay_secs, 36_000);
            for sect in [Sect::Conn, Sect::SelfTest] {
                let mut p = open();
                p.click(UpsHit::Edit(sect));
                p.click(UpsHit::Save);
                assert_eq!(sent(&p).shutdown, cfg.shutdown, "{sect:?}");
            }
        }
    }

    fn texts(els: &[El<UpsHit, UpsField>]) -> Vec<String> {
        els.iter()
            .filter_map(|e| match e {
                El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    fn load_count(p: &UpsPage) -> usize {
        p.cmds.iter().filter(|c| matches!(c, UiCommand::LoadUps(_))).count()
    }

    /// Every save ends with its own answer, so an error arriving meanwhile is another
    /// request's: it changes nothing.
    #[test]
    fn an_error_while_saving_is_not_the_answer() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 900);
        let cancelled = "已取消（未允許系統管理員權限）";
        for answer in [Ok(Vec::new()), Err(cancelled.to_string())] {
            let mut p = UpsPage::settings(Lang::Zh);
            p.connected = true;
            p.apply(settings_view(true).1);
            p.click(UpsHit::Edit(Sect::Shutdown));
            p.click(UpsHit::Save);
            p.apply(UiEvent::Error(Asked::Other, "history".into()));
            let shown = texts(&p.edit_dialog(panel, 96, &m).unwrap());
            assert!(shown.iter().any(|t| t == "儲存中…"), "{shown:?}");
            assert!(!shown.iter().any(|t| t.contains("history")));
            assert_eq!(load_count(&p), 0);
            p.apply(UiEvent::NetworkApplied(p.origin(), answer.clone()));
            assert_eq!(load_count(&p), 1);
            match answer {
                Ok(_) => {
                    assert!(p.edit_dialog(panel, 96, &m).is_none());
                    let shown = texts(&p.build_settings(panel, 96, &m).0);
                    assert!(!shown.iter().any(|t| t.contains("history") || t == "儲存中…"));
                }
                Err(_) => {
                    let shown = texts(&p.edit_dialog(panel, 96, &m).unwrap());
                    assert!(shown.iter().any(|t| t == cancelled), "{shown:?}");
                }
            }
        }
    }

    /// A read still in flight that fails during a calibration reset is not lost: the reset's
    /// answer, either way, reads again.
    #[test]
    fn a_calibration_answer_reads_again() {
        for answer in [Ok(Vec::new()), Err("已取消".to_string())] {
            let mut p = UpsPage::settings(Lang::Zh);
            p.connected = true;
            p.apply(settings_view(true).1);
            p.load();
            p.click(UpsHit::ResetCalibration);
            p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
            assert!(p.busy);
            // Not noted as a failed read either: the answer reads again.
            assert!(!p.load_failed && p.load_error.why().is_none());
            p.apply(UiEvent::UpsCalibrationReset(answer));
            assert!(!p.busy);
            assert_eq!(load_count(&p), 2);
            p.apply(settings_view(true).1);
            p.click(UpsHit::ShutdownOn);
            assert!(matches!(p.cmds.last(), Some(UiCommand::ApplyConfig(..))));
        }
    }

    /// Status pushes retry a failed read once; after that it is "read again". A successful
    /// read starts over.
    #[test]
    fn a_status_push_retries_a_failed_read_once() {
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        let push = |p: &mut UpsPage| p.apply(UiEvent::UpsStatus(Box::default()));
        for _ in 0..2 {
            p.load();
            p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
            let before = load_count(&p);
            push(&mut p);
            assert_eq!(load_count(&p), before + 1);
            for _ in 0..3 {
                p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
                push(&mut p);
            }
            assert_eq!(load_count(&p), before + 1);
            p.click(UpsHit::Reload);
            assert_eq!(load_count(&p), before + 2);
            p.apply(settings_view(true).1);
        }
    }

    /// The read error does not hide what a save or a calibration reset answered.
    #[test]
    fn a_read_error_keeps_the_result_visible() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 900);
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(settings_view(true).1);
        p.click(UpsHit::ResetCalibration);
        p.apply(UiEvent::UpsCalibrationReset(Err("已取消".into())));
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        let shown = texts(&p.build_settings(panel, 96, &m).0);
        assert!(shown.iter().any(|t| t == "已取消"), "{shown:?}");
        assert!(shown.iter().any(|t| t == "無法讀取 UPS 設定：pipe"));
    }

    /// Samples every `hours` minutes over the last `hours` hours.
    fn samples_over(hours: i64) -> Vec<UpsSample> {
        let now = now_secs();
        (0..=60)
            .map(|i| UpsSample {
                ts: now - hours * 3600 + i * hours * 60,
                status: "OL".into(),
                charge: Some(90.0),
                load: Some(20.0),
                input_voltage: Some(110.0),
                output_voltage: Some(110.0),
            })
            .collect()
    }

    /// What the history charts say in place of their lines.
    fn chart_notes(p: &UpsPage) -> Vec<(String, Tone)> {
        let m = ApproxMeasure { dpi: 96 };
        p.build(Rect::new(195, 0, 945, 700), 96, &m)
            .0
            .into_iter()
            .filter_map(|e| match e {
                El::Center(_, t, _, tone) => Some((t, tone)),
                _ => None,
            })
            .collect()
    }

    /// The read-outs of the history charts (one each while they show lines).
    fn chart_probes(p: &UpsPage) -> usize {
        let m = ApproxMeasure { dpi: 96 };
        p.build(Rect::new(195, 0, 945, 700), 96, &m)
            .0
            .iter()
            .filter(|e| matches!(e, El::Probe(_)))
            .count()
    }

    /// S6: a history that cannot be read is said so on the charts, with the reason, and not
    /// shown as a period without samples; the next history that arrives is drawn again.
    #[test]
    fn a_failed_history_read_is_said_on_the_charts() {
        let empty = [
            "這段時間沒有記錄。",
            "No samples in this range.",
            "この期間の記録はありません。",
        ];
        for (lang, want) in [
            (Lang::Zh, "無法讀取歷史記錄：database is locked"),
            (Lang::En, "Cannot read the history: database is locked"),
            (Lang::Ja, "履歴を読み取れません：database is locked"),
        ] {
            let mut p = page();
            p.lang = lang;
            p.apply(UiEvent::UpsHistory(samples_over(6), UpsStats::default()));
            assert_eq!(chart_probes(&p), 2);
            p.apply(UiEvent::UpsHistoryFailed("database is locked".into()));
            let notes = chart_notes(&p);
            assert_eq!(
                notes.iter().filter(|n| **n == (want.to_string(), Tone::Err)).count(),
                2,
                "{notes:?}"
            );
            assert!(!notes.iter().any(|n| empty.contains(&n.0.as_str())), "{notes:?}");
            // Nothing of the history read before is drawn under the message.
            assert_eq!(chart_probes(&p), 0);
            p.apply(UiEvent::UpsHistory(samples_over(6), UpsStats::default()));
            assert!(!chart_notes(&p).iter().any(|n| n.0 == want));
            assert_eq!(chart_probes(&p), 2);
        }
        // The statistics are unknown, not zero.
        let m = ApproxMeasure { dpi: 96 };
        let after = |p: &UpsPage, label: &str| {
            let shown = texts(&p.build(Rect::new(195, 0, 945, 700), 96, &m).0);
            let at = shown.iter().position(|t| t == label).expect(label);
            shown[at + 1..at + 3].to_vec()
        };
        let mut p = page();
        p.apply(UiEvent::UpsHistory(Vec::new(), UpsStats::default()));
        assert_eq!(after(&p, "停電次數"), ["0", "電池供電 0 分 0 秒"]);
        p.apply(UiEvent::UpsHistoryFailed("timeout".into()));
        assert_eq!(after(&p, "停電次數"), ["—", "電池供電 —"]);
        // A range that could not be read leaves nothing to rearrange from.
        let mut p = page();
        p.apply(UiEvent::UpsHistory(samples_over(6), UpsStats::default()));
        p.click(UpsHit::Range(3));
        assert!(p.morph_from.is_some());
        p.apply(UiEvent::UpsHistoryFailed("timeout".into()));
        assert!(p.morph_from.is_none() && p.morph.is_none());
    }

    /// S6: the settings and the history are read apart. Either may fail without the other.
    #[test]
    fn settings_and_history_fail_apart() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 900);
        let unread = "無法讀取 UPS 設定：pipe";
        let applies = |p: &UpsPage| {
            p.cmds
                .iter()
                .filter(|c| matches!(c, UiCommand::ApplyConfig(..)))
                .count()
        };
        // The history fails: the settings are read, shown as usable and can be saved.
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.load();
        p.apply(settings_view(true).1);
        p.apply(UiEvent::UpsHistoryFailed("database is locked".into()));
        let els = p.build_settings(panel, 96, &m).0;
        assert!(els.iter().all(|e| !matches!(e, El::Toggle(_, _, _, false))));
        assert!(!texts(&els).iter().any(|t| t.contains("database is locked")));
        p.click(UpsHit::LinkLossOn);
        assert_eq!(applies(&p), 1);
        // The settings fail: nothing is saved, the history is drawn all the same.
        let mut p = page();
        p.load();
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        p.apply(UiEvent::UpsHistory(samples_over(6), UpsStats::default()));
        assert_eq!(chart_probes(&p), 2);
        p.click(UpsHit::LinkLossOn);
        assert_eq!(applies(&p), 0);
        // Both fail: each place says its own reason.
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.load();
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        p.apply(UiEvent::UpsHistoryFailed("timeout".into()));
        let shown = texts(&p.build_settings(panel, 96, &m).0);
        assert!(shown.iter().any(|t| t == unread), "{shown:?}");
        assert!(!shown.iter().any(|t| t.contains("timeout")));
        let mut p = page();
        p.load();
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        p.apply(UiEvent::UpsHistoryFailed("timeout".into()));
        assert!(chart_notes(&p).iter().any(|n| n.0 == "無法讀取歷史記錄：timeout"));
        p.click(UpsHit::LinkLossOn);
        assert_eq!(applies(&p), 0);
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
        assert_eq!(
            p.cmds.last(),
            Some(&UiCommand::Operate(Origin::Ups, Operation::CancelShutdown))
        );
        // Settings: enabling without a server is an error; with one it applies.
        assert!(!p.dirty());
        // The monitoring switch without a server opens the connection card instead of saving.
        let before = p.cmds.len();
        p.click(UpsHit::Enabled);
        assert_eq!(p.editing, Some(Sect::Conn));
        assert_eq!(p.cmds.len(), before);
        assert_eq!(p.current().unwrap_err(), "伺服器位址不正確");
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
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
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
        p.apply(UiEvent::NetworkApplied(p.origin(), Ok(vec![])));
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

    /// The settings read and a save under way, on the state page or the one under Settings.
    /// Whether `p` is waiting for the answer to a save (for the control center's tests).
    pub(crate) fn is_saving(p: &UpsPage) -> bool {
        p.busy
    }

    pub(crate) fn saving(settings: bool) -> UpsPage {
        let mut p = if settings {
            UpsPage::settings(Lang::Zh)
        } else {
            UpsPage::new(Lang::Zh)
        };
        p.connected = true;
        p.apply(settings_view(true).1);
        p.click(UpsHit::LinkLossOn);
        assert!(p.busy);
        p
    }

    /// S10: another page's answer to its save is not this page's; nor is the other
    /// instance's (the state page and the one under Settings save apart).
    #[test]
    fn another_pages_answer_is_not_this_pages() {
        for (settings, own) in [(false, Origin::Ups), (true, Origin::UpsSettings)] {
            let mut p = saving(settings);
            assert_eq!(p.origin(), own);
            assert!(matches!(p.cmds.last(), Some(UiCommand::ApplyConfig(o, _)) if *o == own));
            let loads = p.cmds.len();
            for other in Origin::ALL.into_iter().filter(|o| *o != own) {
                p.apply(UiEvent::NetworkApplied(other, Err("another page".into())));
            }
            assert!(p.busy && p.result.is_none());
            assert_eq!(p.cmds.len(), loads, "nothing is read again yet");
            p.apply(UiEvent::NetworkApplied(own, Err("已取消".into())));
            assert!(!p.busy);
            assert_eq!(p.result, Some(Err("已取消".into())));
        }
    }

    /// A failed read of the settings is this page's only when the error is of that kind: an
    /// error of another request while the page reads leaves it waiting for its own answer.
    #[test]
    fn only_a_failed_ups_read_is_a_failed_read() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 900);
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(settings_view(true).1);
        p.load();
        for kind in Asked::ALL.into_iter().filter(|k| *k != Asked::Ups) {
            p.apply(UiEvent::Error(kind, "another request".into()));
        }
        assert!(!p.load_failed && p.load_error.why().is_none());
        assert!(!texts(&p.build_settings(panel, 96, &m).0)
            .iter()
            .any(|t| t.contains("another request")));
        // Its own answer still ends the read, either way.
        p.apply(UiEvent::Error(Asked::Ups, "pipe".into()));
        assert!(p.load_failed);
        assert!(texts(&p.build_settings(panel, 96, &m).0)
            .iter()
            .any(|t| t == "無法讀取 UPS 設定：pipe"));
        p.click(UpsHit::Reload);
        p.apply(settings_view(true).1);
        p.click(UpsHit::ShutdownOn);
        assert!(matches!(p.cmds.last(), Some(UiCommand::ApplyConfig(..))));
    }

    /// The connection test and the searches are answered by their own events, a failure
    /// included: an error of another request does not end the wait.
    #[test]
    fn a_test_ends_with_its_own_answer() {
        let mut p = UpsPage::settings(Lang::Zh);
        p.connected = true;
        p.apply(settings_view(true).1);
        p.click(UpsHit::Edit(Sect::Conn));
        p.click(UpsHit::Test);
        assert!(matches!(p.cmds.last(), Some(UiCommand::UpsTest { .. })));
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.working && p.test.is_none());
        p.apply(UiEvent::UpsTested(Err("login failed".into())));
        assert!(!p.working);
        assert_eq!(p.test, Some(Err("login failed".into())));
    }

    /// The line of a failed read slides in and out, on the settings page and in its dialogs.
    #[test]
    fn the_message_of_a_failed_read_slides() {
        for sect in [None, Some(Sect::Conn), Some(Sect::Shutdown), Some(Sect::SelfTest)] {
            crate::form::notice_checks::check(
                || {
                    let mut p = UpsPage::settings(Lang::Zh);
                    p.connected = true;
                    p.apply(settings_view(true).1);
                    if let Some(s) = sect {
                        p.click(UpsHit::Edit(s));
                        assert!(p.editing.is_some());
                    }
                    p
                },
                |p, why| {
                    p.load();
                    p.apply(UiEvent::Error(Asked::Ups, why.into()));
                },
                |p| {
                    p.load();
                    p.apply(settings_view(true).1);
                },
                Some(UpsHit::Reload),
            );
        }
    }

    /// So does the line of a failed "cancel" on the state page.
    #[test]
    fn the_message_of_a_failed_operation_slides() {
        crate::form::notice_checks::check(
            || {
                let mut p = UpsPage::new(Lang::Zh);
                p.connected = true;
                p.apply(settings_view(true).1);
                p
            },
            |p, why| p.apply(UiEvent::Operated(Origin::Ups, Err(why.into()))),
            |p| p.apply(UiEvent::Operated(Origin::Ups, Ok(()))),
            None,
        );
    }
}
