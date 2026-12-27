//! Forwarding page (M5): channels (e-mail, Telegram, Discord, ntfy, Pushover, webhook) and
//! rules. Edits go into a draft; "apply" saves the draft and the typed secrets through UAC
//! (like the other pages). Test messages go through the saved channel. Platform-neutral; the
//! layout is built once per frame as a list of elements that painting and hit-testing share.

use crate::bridge::{Asked, ConfigChange, ForwardView, Operation, Origin, UiCommand, UiEvent};
use crate::form::{
    message_row, operation_failed_text, read_failed_text, reveal_alpha, Failure, MessageRow, Notice, Reading,
};
use crate::text::{tr, Lang};
use nlm_core::config::SmtpSecurity;
use nlm_core::forward::{Actions, Channel, ChannelKind, ChannelStatus, ForwardConfig, Hours, Match, Rule};
use nlm_core::notification::{Severity, Source};
use nlm_fluent::color::Rgb;
use nlm_fluent::frame::{Align, Font, Frame, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput::{self as ti, Edit, Key, KeyReply, TextInput};
use nlm_fluent::theme::Theme;
use nlm_fluent::widgets::{self, Interaction, ScrollBar};
use nlm_fluent::Rect;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Name,
    Host,
    Port,
    User,
    Secret,
    From,
    To,
    ChatId,
    Server,
    Topic,
    UserKey,
    Url,
    Keywords,
    Exclude,
    Origin,
    HoursFrom,
    HoursTo,
}

/// Channel types, in the order of the type buttons.
const KINDS: [&str; 6] = ["email", "telegram", "discord", "ntfy", "pushover", "webhook"];
const SOURCES: [Source; 5] = [
    Source::Smtp,
    Source::Syslog,
    Source::Snmp,
    Source::Webhook,
    Source::System,
];
const LEVELS: [Severity; 6] = [
    // "全部": no condition on the severity (the default of a new rule).
    Severity::Debug,
    Severity::Info,
    Severity::Notice,
    Severity::Warning,
    Severity::Error,
    Severity::Critical,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FwdHit {
    /// Read the settings again (after a failed read).
    Reload,
    Area,
    Scrollbar,
    AddChannel,
    AddRule,
    ChannelToggle(usize),
    ChannelTest(usize),
    /// "Send a test message" in the channel editor.
    EditorTest,
    /// Fills the e-mail editor with Gmail's server settings.
    GmailPreset,
    /// Opens / closes the rule's severity drop-down.
    LevelMenu,
    /// Opens [`LINKS`]`[i]` in the browser.
    Link(usize),
    ChannelEdit(usize),
    ChannelDelete(usize),
    RuleToggle(usize),
    RuleUp(usize),
    RuleDown(usize),
    RuleEdit(usize),
    RuleDelete(usize),
    RetryFailed,
    Apply,
    Revert,
    Input(Field),
    Reveal,
    Kind(usize),
    Security(SmtpSecurity),
    VerifyTls,
    Level(Severity),
    Source(usize),
    Hours,
    Day(usize),
    Target(usize),
    Toast,
    MarkRead,
    Archive,
    Stop,
    Done,
    Cancel,
}

#[derive(Debug, Clone, PartialEq)]
enum Editing {
    None,
    Channel {
        index: Option<usize>,
        draft: Channel,
    },
    Rule {
        index: Option<usize>,
        draft: Rule,
        hours_on: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TestState {
    Busy,
    Done(Result<(), String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Primary,
    Secondary,
    Muted,
    Ok,
    Err,
    Caution,
}

/// One thing on the page.
enum El {
    Card(Rect),
    Text(Rect, String, Font, Tone),
    /// Wrapped text (several lines).
    Para(Rect, String, Font, Tone),
    Label(Rect, String),
    Button(Rect, FwdHit, String, bool, bool),
    /// Borderless button (a card's 測試 / 編輯 / 刪除): fill only when pointed at.
    Subtle(Rect, FwdHit, String, bool),
    /// Flat text button with an optional icon and font (Tor ui-design §6.5): the page's
    /// "+ 新增通道" in the action row, the help links in the editor.
    Flat(Rect, FwdHit, String, Option<char>, Font, bool),
    /// Tool icon button (Tor ui-design §6.5): 28 × 28, a Segoe Fluent Icons glyph.
    Icon(Rect, FwdHit, char, bool),
    /// Pill segmented control (Tor ui-design §6.2): the outer rect and each segment's
    /// (rect, hit, label, selected).
    Segments(Rect, Vec<(Rect, FwdHit, String, bool)>),
    Toggle(Rect, FwdHit, bool, bool),
    Input(Rect, Field, &'static str),
    /// The start of a message line on its way in or out: (what is seen of it, opacity).
    Reveal(Rect, f32),
    /// Its end.
    RevealEnd,
    /// The channel editor's box (above the darkened page).
    Dialog(Rect),
    /// A drop-down's button (rect, hit, current value, open).
    Trigger(Rect, FwdHit, String, bool),
    /// An open drop-down: the flyout and the action of each item.
    Menu(Box<nlm_fluent::flyout::Flyout>, Vec<FwdHit>),
}

impl El {
    fn shift(&mut self, dy: i32) {
        match self {
            El::Card(r)
            | El::Text(r, ..)
            | El::Para(r, ..)
            | El::Label(r, _)
            | El::Button(r, ..)
            | El::Subtle(r, ..)
            | El::Flat(r, ..)
            | El::Icon(r, ..)
            | El::Toggle(r, ..)
            | El::Input(r, ..)
            | El::Trigger(r, ..)
            | El::Reveal(r, _)
            | El::Dialog(r) => r.y += dy,
            El::Segments(r, segs) => {
                r.y += dy;
                segs.iter_mut().for_each(|g| g.0.y += dy);
            }
            El::RevealEnd | El::Menu(..) => {}
        }
    }
}

/// The line of `notice` saying `text`, as far as it has come, with a button (hit, label,
/// enabled); returns the y below. The text begins `lead` under `y`. On its way out the button
/// does nothing.
#[allow(clippy::too_many_arguments)]
fn notice_row(
    v: &mut Vec<El>,
    (x, y, cw): (i32, i32, i32),
    lead: i32,
    notice: &Notice,
    text: String,
    button: Option<(FwdHit, &str, bool)>,
    now: std::time::Instant,
    (dpi, measure): (u32, &dyn Measure),
) -> i32 {
    let Some(t) = notice.shown(now) else { return y };
    // `message_row` leaves 8 above its text.
    let row = message_row(
        x,
        y + lead - scale(8, dpi),
        cw,
        &text,
        button.map(|b| b.1),
        dpi,
        measure,
    );
    let (row, clip) = row.reveal((x, y, cw), t);
    v.push(El::Reveal(clip, reveal_alpha(t)));
    v.push(message_text(&row, text));
    if let Some((hit, label, enabled)) = button {
        let enabled = enabled && notice.why().is_some();
        v.push(El::Subtle(row.button, hit, label.into(), enabled));
    }
    v.push(El::RevealEnd);
    row.bottom
}

/// The text of a [`MessageRow`], in the colour of errors.
fn message_text(row: &MessageRow, text: String) -> El {
    if row.lines > 1 {
        El::Para(row.text, text, Font::Caption, Tone::Err)
    } else {
        El::Text(row.text, text, Font::Caption, Tone::Err)
    }
}

pub struct ForwardPage {
    lang: Lang,
    saved: Option<ForwardView>,
    draft: ForwardConfig,
    /// Typed secrets waiting for "apply": Some(value) set, None clear.
    secrets: HashMap<String, Option<String>>,
    editing: Editing,
    /// The rule dialog's severity drop-down is open.
    level_menu: bool,
    /// Morphing chevrons of the drop-down buttons (Tor ui-design §5.4).
    chevrons: nlm_fluent::widgets::Chevrons,
    /// Switch knobs on standard springs (Tor ui-design §6.1), by the switch's hit.
    toggles: nlm_fluent::widgets::Chevrons,
    /// Segmented-control pill edges (Tor ui-design §6.2).
    springs: nlm_fluent::widgets::Springs,
    /// Hover fades of the controls (Tor ui-design §5.2).
    hovers: nlm_fluent::widgets::Hovers,
    inputs: HashMap<Field, TextInput>,
    focus: Option<Field>,
    error: Option<String>,
    scroll: i32,
    grab: Option<i32>,
    busy: bool,
    /// Reading the settings: what saves them waits for it.
    reading: Reading,
    /// The last failure of an operation asked for here.
    failure: Failure,
    result: Option<Result<Vec<String>, String>>,
    tests: HashMap<String, TestState>,
    pub connected: bool,
    pub commands: Vec<UiCommand>,
    /// The time to paint at; `None` is the wall clock (tests set it).
    pub clock: Option<std::time::Instant>,
}

/// Help pages opened from the channel editor.
const LINKS: [&str; 2] = [
    "https://myaccount.google.com/apppasswords",
    "https://support.google.com/accounts/answer/185833",
];

fn kind_label(l: Lang, k: &str) -> &'static str {
    match k {
        "email" => tr(l, "電子郵件", "E-mail"),
        "telegram" => "Telegram",
        "discord" => "Discord",
        "ntfy" => "ntfy",
        "pushover" => "Pushover",
        _ => "Webhook",
    }
}

fn new_kind(i: usize) -> ChannelKind {
    match KINDS[i] {
        "email" => ChannelKind::Email {
            host: String::new(),
            port: 587,
            security: SmtpSecurity::StartTls,
            username: String::new(),
            from: String::new(),
            to: Vec::new(),
            verify_tls: true,
        },
        "telegram" => ChannelKind::Telegram { chat_id: String::new() },
        "discord" => ChannelKind::Discord {},
        "ntfy" => ChannelKind::Ntfy {
            server: "https://ntfy.sh".into(),
            topic: String::new(),
        },
        "pushover" => ChannelKind::Pushover {
            user_key: String::new(),
        },
        _ => ChannelKind::Webhook { url: String::new() },
    }
}

fn level_label(l: Lang, s: Severity) -> &'static str {
    match s {
        Severity::Debug => tr(l, "全部", "All"),
        Severity::Info => tr(l, "資訊", "Info"),
        Severity::Notice => tr(l, "注意", "Notice"),
        Severity::Warning => tr(l, "警告", "Warning"),
        Severity::Error => tr(l, "錯誤", "Error"),
        Severity::Critical => tr(l, "嚴重", "Critical"),
    }
}

fn source_label(l: Lang, s: Source) -> &'static str {
    match s {
        Source::Smtp => tr(l, "郵件", "Mail"),
        Source::Syslog => "Syslog",
        Source::Snmp => "SNMP",
        Source::Webhook => "Webhook",
        _ => tr(l, "系統", "System"),
    }
}

fn hhmm(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

fn parse_hhmm(s: &str) -> Option<u16> {
    let (h, mm) = s.trim().split_once(':')?;
    let (h, mm): (u16, u16) = (h.trim().parse().ok()?, mm.trim().parse().ok()?);
    (h <= 24 && mm < 60 && h * 60 + mm <= 1440).then_some(h * 60 + mm)
}

fn split_list(s: &str) -> Vec<String> {
    s.split([',', '，', '、', ';'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

fn new_id(taken: &[&str]) -> String {
    loop {
        let id = nlm_core::token::random_token()[..8].to_string();
        if !taken.contains(&id.as_str()) {
            return id;
        }
    }
}

/// Segoe Fluent Icons: move a rule down / up.
const GLYPH_DOWN: char = '\u{E74B}';
const GLYPH_UP: char = '\u{E74A}';

/// A pill segmented control at (x, y) (Tor ui-design §6.2): 28 high, each segment its text
/// + 28 wide and 24 high, inset 2 px in the outer shape.
fn segments(x: i32, y: i32, items: &[(FwdHit, String, bool)], dpi: u32, measure: &dyn Measure) -> El {
    let s = |v| scale(v, dpi);
    let inset = s(2);
    let mut sx = x + inset;
    let mut segs = Vec::with_capacity(items.len());
    for (hit, label, selected) in items {
        let w = measure.text_width(label, Font::Body) + s(28);
        segs.push((
            Rect::new(sx, y + inset, w, s(28) - 2 * inset),
            *hit,
            label.clone(),
            *selected,
        ));
        sx += w;
    }
    El::Segments(Rect::new(x, y, sx - x + inset, s(28)), segs)
}

impl ForwardPage {
    /// The time to lay out and paint at.
    fn now(&self) -> std::time::Instant {
        self.clock.unwrap_or_else(std::time::Instant::now)
    }

    /// A drop-down chevron, a switch, a pill, a hover fade or a message line is still moving.
    pub fn animating(&self, now: std::time::Instant) -> bool {
        self.chevrons.animating(now)
            || self.toggles.animating(now)
            || self.springs.animating(now)
            || self.hovers.animating(now)
            || self.reading.notice.animating(now)
            || self.failure.notice.animating(now)
    }

    pub fn new(lang: Lang) -> Self {
        Self {
            lang,
            saved: None,
            draft: ForwardConfig::default(),
            secrets: HashMap::new(),
            chevrons: nlm_fluent::widgets::Chevrons::default(),
            toggles: nlm_fluent::widgets::Chevrons::default(),
            springs: nlm_fluent::widgets::Springs::default(),
            hovers: nlm_fluent::widgets::Hovers::default(),
            editing: Editing::None,
            level_menu: false,
            inputs: HashMap::new(),
            focus: None,
            error: None,
            scroll: 0,
            grab: None,
            busy: false,
            reading: Reading::default(),
            failure: Failure::default(),
            result: None,
            tests: HashMap::new(),
            connected: false,
            commands: Vec::new(),
            clock: None,
        }
    }

    pub fn load(&mut self) {
        self.reading.ask();
        self.failure.ask();
        self.commands.push(UiCommand::LoadForward);
    }

    fn enabled(&self) -> bool {
        self.connected && self.saved.is_some() && !self.busy
    }

    pub fn dirty(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| s.config != self.draft) || !self.secrets.is_empty()
    }

    fn status(&self, id: &str) -> Option<&ChannelStatus> {
        self.saved.as_ref()?.status.channels.iter().find(|c| c.id == id)
    }

    fn secret_stored(&self, id: &str) -> bool {
        match self.secrets.get(id) {
            Some(Some(_)) => true,
            Some(None) => false,
            None => self.status(id).is_some_and(|s| s.secret_set),
        }
    }

    /// The channel as saved, unchanged in the draft (only those can be tested).
    /// Any channel in the draft can be tested, applied or not (the service tests the draft).
    fn testable(&self, i: usize) -> bool {
        i < self.draft.channels.len()
    }

    /// The test command for a channel as drafted, with its typed secret.
    fn test_command(&mut self, c: &Channel, typed: Option<String>) {
        self.tests.insert(c.id.clone(), TestState::Busy);
        self.commands.push(UiCommand::TestChannel(Box::new(c.clone()), typed));
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Forward(v) => {
                // Unsaved edits survive a reload unless the saved configuration changed.
                let keep = self.dirty() && self.saved.as_ref().is_some_and(|s| s.config == v.config);
                if !keep {
                    self.draft = v.config.clone();
                    self.secrets.clear();
                }
                self.saved = Some(*v);
                self.reading.done(self.now());
                self.failure.read(self.now());
            }
            UiEvent::ForwardStatus(st) => {
                if let Some(s) = &mut self.saved {
                    s.status = st;
                }
            }
            UiEvent::SmtpStatus(x) => {
                if let Some(s) = &mut self.saved {
                    s.receivers.smtp = Some(x);
                }
            }
            UiEvent::SyslogStatus(x) => {
                if let Some(s) = &mut self.saved {
                    s.receivers.syslog = Some(x);
                }
            }
            UiEvent::SnmpStatus(x) => {
                if let Some(s) = &mut self.saved {
                    s.receivers.snmp = Some(x);
                }
            }
            UiEvent::WebhookStatus(x) => {
                if let Some(s) = &mut self.saved {
                    s.receivers.webhook = Some(x);
                }
            }
            UiEvent::ChannelTested(id, r) => {
                self.tests.insert(id, TestState::Done(r));
            }
            UiEvent::NetworkApplied(o, r) if o == Origin::Forward && self.busy => {
                self.busy = false;
                if r.is_ok() {
                    self.secrets.clear();
                }
                self.result = Some(r);
                self.load();
            }
            UiEvent::Operated(Origin::Forward, r) => self.failure.answered(r, self.now()),
            // Only what this page shows ends with an error: reading its settings. A save and
            // the rest have an answer of their own on every path (this never ends them).
            UiEvent::Error(Asked::Forward, e) => self.reading.fail(&e, self.now()),
            _ => {}
        }
    }

    // ------------------------------------------------------------------ editing

    fn input(&self, f: Field) -> String {
        self.inputs.get(&f).map(|t| t.text().to_string()).unwrap_or_default()
    }

    fn set_inputs(&mut self, fields: &[(Field, String)]) {
        self.inputs.clear();
        self.focus = None;
        for (f, v) in fields {
            let (max, accept): (usize, fn(char) -> bool) = match f {
                Field::Port => (5, ti::digit_char),
                Field::HoursFrom | Field::HoursTo => (5, |c| c.is_ascii_digit() || c == ':'),
                Field::Keywords | Field::Exclude | Field::To => (400, ti::any_char),
                Field::Secret | Field::Url => (400, ti::any_char),
                _ => (120, ti::any_char),
            };
            let mut t = TextInput::new(v, max, accept);
            if *f == Field::Secret {
                t.masked = true;
            }
            self.inputs.insert(*f, t);
        }
    }

    fn channel_fields(c: &Channel) -> Vec<(Field, String)> {
        let mut v = vec![(Field::Name, c.name.clone()), (Field::Secret, String::new())];
        match &c.kind {
            ChannelKind::Email {
                host,
                port,
                username,
                from,
                to,
                ..
            } => {
                v.push((Field::Host, host.clone()));
                v.push((Field::Port, port.to_string()));
                v.push((Field::User, username.clone()));
                v.push((Field::From, from.clone()));
                v.push((Field::To, to.join(", ")));
            }
            ChannelKind::Telegram { chat_id } => v.push((Field::ChatId, chat_id.clone())),
            ChannelKind::Discord {} => {}
            ChannelKind::Ntfy { server, topic } => {
                v.push((Field::Server, server.clone()));
                v.push((Field::Topic, topic.clone()));
            }
            ChannelKind::Pushover { user_key } => v.push((Field::UserKey, user_key.clone())),
            ChannelKind::Webhook { url } => v.push((Field::Url, url.clone())),
        }
        v
    }

    fn open_channel(&mut self, index: Option<usize>) {
        let draft = match index.and_then(|i| self.draft.channels.get(i)) {
            Some(c) => c.clone(),
            None => {
                let taken: Vec<&str> = self.draft.channels.iter().map(|c| c.id.as_str()).collect();
                Channel {
                    id: new_id(&taken),
                    name: String::new(),
                    enabled: true,
                    kind: new_kind(1),
                }
            }
        };
        let fields = Self::channel_fields(&draft);
        self.set_inputs(&fields);
        self.editing = Editing::Channel { index, draft };
        self.error = None;
        // Edited in place: the page stays where it is.
    }

    fn open_rule(&mut self, index: Option<usize>) {
        let draft = match index.and_then(|i| self.draft.rules.get(i)) {
            Some(r) => r.clone(),
            None => {
                let taken: Vec<&str> = self.draft.rules.iter().map(|r| r.id.as_str()).collect();
                Rule {
                    id: new_id(&taken),
                    name: String::new(),
                    enabled: true,
                    when: Match::default(),
                    then: Actions {
                        forward: self
                            .draft
                            .channels
                            .first()
                            .map(|c| vec![c.id.clone()])
                            .unwrap_or_default(),
                        ..Default::default()
                    },
                }
            }
        };
        let hours = draft.when.hours.unwrap_or(Hours {
            from: 22 * 60,
            to: 7 * 60,
            days: [true; 7],
        });
        self.set_inputs(&[
            (Field::Name, draft.name.clone()),
            (Field::Keywords, draft.when.keywords.join(", ")),
            (Field::Exclude, draft.when.exclude.join(", ")),
            (Field::Origin, draft.when.origin.clone()),
            (Field::HoursFrom, hhmm(hours.from)),
            (Field::HoursTo, hhmm(hours.to)),
        ]);
        let hours_on = draft.when.hours.is_some();
        let mut draft = draft;
        draft.when.hours = Some(hours);
        self.editing = Editing::Rule { index, draft, hours_on };
        self.error = None;
    }

    /// Reads the boxes into the draft being edited; Err: what is wrong.
    fn read_editor(&mut self) -> Result<(), String> {
        let l = self.lang;
        let get = |f| self.input(f).trim().to_string();
        let (name, secret) = (get(Field::Name), self.input(Field::Secret));
        let (host, port, user, from, to) = (
            get(Field::Host),
            get(Field::Port),
            get(Field::User),
            get(Field::From),
            get(Field::To),
        );
        let (chat, server, topic, key, url) = (
            get(Field::ChatId),
            get(Field::Server),
            get(Field::Topic),
            get(Field::UserKey),
            get(Field::Url),
        );
        let (kw, ex, origin, hf, ht) = (
            get(Field::Keywords),
            get(Field::Exclude),
            get(Field::Origin),
            get(Field::HoursFrom),
            get(Field::HoursTo),
        );
        let stored = |s: &Self, id: &str| s.secret_stored(id);
        match &mut self.editing {
            Editing::Channel { draft, .. } => {
                draft.name = name;
                match &mut draft.kind {
                    ChannelKind::Email {
                        host: h,
                        port: p,
                        username,
                        from: fr,
                        to: t,
                        ..
                    } => {
                        *h = host;
                        *p = port.parse().unwrap_or(0);
                        *username = user;
                        *fr = from;
                        *t = split_list(&to);
                    }
                    ChannelKind::Telegram { chat_id } => *chat_id = chat,
                    ChannelKind::Discord {} => {}
                    ChannelKind::Ntfy { server: s, topic: t } => {
                        *s = server;
                        *t = topic;
                    }
                    ChannelKind::Pushover { user_key } => *user_key = key,
                    ChannelKind::Webhook { url: u } => *u = url,
                }
                let draft = draft.clone();
                if draft.name.is_empty() {
                    return Err(tr(l, "請輸入名稱", "Enter a name").into());
                }
                if let Some(e) = draft.kind.issue() {
                    return Err(e.into());
                }
                if draft.kind.secret_required() && secret.is_empty() && !stored(self, &draft.id) {
                    return Err(match draft.kind {
                        ChannelKind::Email { .. } => tr(l, "請輸入郵件密碼", "Enter the mail password"),
                        ChannelKind::Telegram { .. } => tr(l, "請輸入 Bot token", "Enter the bot token"),
                        ChannelKind::Discord {} => tr(l, "請輸入 Webhook 網址", "Enter the webhook URL"),
                        _ => tr(l, "請輸入應用程式權杖", "Enter the application token"),
                    }
                    .into());
                }
                if matches!(draft.kind, ChannelKind::Discord {})
                    && !secret.is_empty()
                    && !secret.starts_with("https://")
                {
                    return Err(tr(
                        l,
                        "Webhook 網址需以 https:// 開頭",
                        "The webhook URL must start with https://",
                    )
                    .into());
                }
                Ok(())
            }
            Editing::Rule { draft, hours_on, .. } => {
                draft.name = name;
                draft.when.keywords = split_list(&kw);
                draft.when.exclude = split_list(&ex);
                draft.when.origin = origin;
                let hours_on = *hours_on;
                if draft.name.is_empty() {
                    return Err(tr(l, "請輸入名稱", "Enter a name").into());
                }
                if hours_on {
                    let (Some(f), Some(t)) = (parse_hhmm(&hf), parse_hhmm(&ht)) else {
                        return Err(tr(l, "時段格式為 HH:MM", "Times are HH:MM").into());
                    };
                    let days = draft.when.hours.map(|h| h.days).unwrap_or([true; 7]);
                    if !days.iter().any(|d| *d) {
                        return Err(tr(l, "請至少選一天", "Pick at least one day").into());
                    }
                    draft.when.hours = Some(Hours {
                        from: f.min(1439),
                        to: t,
                        days,
                    });
                }
                Ok(())
            }
            Editing::None => Ok(()),
        }
    }

    fn finish(&mut self) {
        self.level_menu = false;
        self.blur();
        if let Err(e) = self.read_editor() {
            self.error = Some(e);
            return;
        }
        let secret = self.input(Field::Secret);
        match std::mem::replace(&mut self.editing, Editing::None) {
            Editing::Channel { index, draft } => {
                if !secret.is_empty() {
                    self.secrets.insert(draft.id.clone(), Some(secret));
                }
                match index {
                    Some(i) => self.draft.channels[i] = draft,
                    None => self.draft.channels.push(draft),
                }
            }
            Editing::Rule {
                index,
                mut draft,
                hours_on,
            } => {
                if !hours_on {
                    draft.when.hours = None;
                }
                match index {
                    Some(i) => self.draft.rules[i] = draft,
                    None => self.draft.rules.push(draft),
                }
            }
            Editing::None => {}
        }
        self.inputs.clear();
        self.error = None;
        self.result = None;
    }

    pub fn blur(&mut self) -> bool {
        self.focus.take().is_some()
    }

    // ------------------------------------------------------------------ layout

    fn viewport(panel: Rect, dpi: u32) -> Rect {
        let top = scale(m::FIRST_CARD_Y, dpi) - scale(4, dpi);
        Rect::new(panel.x, top, panel.w, (panel.bottom() - top).max(0))
    }

    fn build(&self, panel: Rect, dpi: u32, measure: &dyn Measure) -> (Vec<El>, i32) {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let on = self.enabled();
        let bw = |t: &str| measure.text_width(t, Font::Body) + s(28);
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        // While a channel is edited (in its card), the rest of the page waits.
        let channel_edit = match &self.editing {
            Editing::Channel { index, draft } => Some((*index, draft)),
            _ => None,
        };
        let free = on && self.editing == Editing::None;
        let now = self.now();
        let notice = &self.reading.notice;
        let text = read_failed_text(l, notice.last());
        let again = self.connected && self.reading.can_retry();
        let button = (FwdHit::Reload, tr(l, "重新讀取", "Read again"), again);
        y = notice_row(
            &mut v,
            (x, y, cw),
            s(8),
            notice,
            text,
            Some(button),
            now,
            (dpi, measure),
        );
        y += notice.part(s(m::CARD_GAP), now);
        if self.reading.error().is_some() && self.saved.is_none() {
            return (v, y + s(16));
        }
        // The page itself (an editor, when open, is a dialog above it: see `dialog`).
        {
            {
                // A failed read: nothing changes or applies the draft. Tests, "revert" and
                // "retry" save no settings.
                let usable = free;
                let on = free && self.reading.error().is_none();
                // ---- where notifications come from (the receivers' state)
                if let Some(rx) = self.saved.as_ref().map(|s| &s.receivers) {
                    use nlm_core::smtp::SmtpState;
                    v.push(El::Text(
                        Rect::new(x, y + s(5), cw, s(22)),
                        tr(l, "接收來源", "Receivers").into(),
                        Font::BodyStrong,
                        Tone::Primary,
                    ));
                    y += s(36);
                    let line = |state: Option<&SmtpState>, received: Option<u64>| -> (String, Tone) {
                        match state {
                            None => ("—".into(), Tone::Muted),
                            Some(SmtpState::Off) => (tr(l, "關閉", "Off").into(), Tone::Muted),
                            Some(SmtpState::Listening) => (
                                match l {
                                    Lang::Zh => format!("接收中 · 已收 {} 則", received.unwrap_or(0)),
                                    Lang::En => format!("Listening · {} received", received.unwrap_or(0)),
                                    Lang::Ja => format!("受信中 · {} 件受信", received.unwrap_or(0)),
                                },
                                Tone::Ok,
                            ),
                            Some(SmtpState::NotManaged) => {
                                (tr(l, "直連未管理", "Link not managed").into(), Tone::Caution)
                            }
                            Some(SmtpState::Waiting(e)) => (e.clone(), Tone::Caution),
                            Some(SmtpState::NeedsPassword) => {
                                (tr(l, "需要密碼", "Needs a password").into(), Tone::Caution)
                            }
                        }
                    };
                    let items = [
                        (
                            tr(l, "電子郵件（SMTP）", "E-mail (SMTP)"),
                            line(rx.smtp.as_ref().map(|x| &x.state), rx.smtp.as_ref().map(|x| x.received)),
                        ),
                        (
                            "Syslog",
                            line(
                                rx.syslog.as_ref().map(|x| &x.state),
                                rx.syslog.as_ref().map(|x| x.received),
                            ),
                        ),
                        (
                            "SNMP Trap",
                            line(rx.snmp.as_ref().map(|x| &x.state), rx.snmp.as_ref().map(|x| x.received)),
                        ),
                        (
                            "Webhook",
                            line(
                                rx.webhook.as_ref().map(|x| &x.state),
                                rx.webhook.as_ref().map(|x| x.received),
                            ),
                        ),
                    ];
                    let card = Rect::new(x, y, cw, s(16) + 2 * s(28));
                    v.push(El::Card(card));
                    let half = (cw - 2 * pad) / 2;
                    for (i, (name, (text, tone))) in items.into_iter().enumerate() {
                        let cx = card.x + pad + (i as i32 % 2) * half;
                        let cy = card.y + s(10) + (i as i32 / 2) * s(28);
                        v.push(El::Text(
                            Rect::new(cx, cy, s(14), s(20)),
                            "●".into(),
                            Font::Caption,
                            tone,
                        ));
                        v.push(El::Text(
                            Rect::new(cx + s(18), cy, s(140), s(20)),
                            name.into(),
                            Font::Body,
                            Tone::Primary,
                        ));
                        v.push(El::Text(
                            Rect::new(cx + s(160), cy, half - s(170), s(20)),
                            text,
                            Font::Caption,
                            tone,
                        ));
                    }
                    y = card.bottom() + s(m::CARD_GAP).max(s(14));
                }
                // ---- channels
                let add = tr(l, "新增通道", "Add channel");
                v.push(El::Text(
                    Rect::new(x, y + s(5), cw, s(22)),
                    tr(l, "通道", "Channels").into(),
                    Font::BodyStrong,
                    Tone::Primary,
                ));
                // The page's action row (Tor ui-design §6.5): "+ 新增通道" as a flat button.
                let aw = widgets::flat_button_width(add, true, Font::Action, dpi, measure);
                v.push(El::Flat(
                    Rect::new(x + cw - aw, y + s(1), aw, s(m::FLAT_BUTTON_H)),
                    FwdHit::AddChannel,
                    add.into(),
                    Some(widgets::GLYPH_ADD),
                    Font::Action,
                    on,
                ));
                y += s(40);
                if self.draft.channels.is_empty() && channel_edit.is_none() {
                    v.push(El::Text(
                        Rect::new(x, y, cw, s(20)),
                        tr(
                            l,
                            "尚未設定通道：新增一個郵件、Telegram、Discord、ntfy、Pushover 或 Webhook 通道。",
                            "No channels yet: add e-mail, Telegram, Discord, ntfy, Pushover or a webhook.",
                        )
                        .into(),
                        Font::Caption,
                        Tone::Muted,
                    ));
                    y += s(30);
                }
                for (i, c) in self.draft.channels.iter().enumerate() {
                    let card = Rect::new(x, y, cw, s(64));
                    v.push(El::Card(card));
                    // Switch 30 px from the card's right, row-end flat buttons on its centre
                    // line (Tor ui-design §6.1, §6.5).
                    let cy = card.y + card.h / 2;
                    let toggle = crate::form::toggle_rect(card.right(), cy, dpi);
                    v.push(El::Toggle(toggle, FwdHit::ChannelToggle(i), c.enabled, on));
                    let mut bx = toggle.x - s(16);
                    let mut buttons = Vec::new();
                    for (hit, label) in [
                        (FwdHit::ChannelDelete(i), tr(l, "刪除", "Delete")),
                        (FwdHit::ChannelEdit(i), tr(l, "編輯", "Edit")),
                        (FwdHit::ChannelTest(i), tr(l, "測試", "Test")),
                    ] {
                        let w = crate::form::flat_w(measure, label, dpi);
                        bx -= w;
                        let enabled = match hit {
                            FwdHit::ChannelTest(_) => {
                                usable && self.testable(i) && self.tests.get(&c.id) != Some(&TestState::Busy)
                            }
                            _ => on,
                        };
                        buttons.push(El::Subtle(
                            Rect::new(bx, cy - s(m::FLAT_BUTTON_H) / 2, w, s(m::FLAT_BUTTON_H)),
                            hit,
                            label.into(),
                            enabled,
                        ));
                        bx -= s(4);
                    }
                    v.extend(buttons);
                    let tw = (bx - card.x - pad).max(s(80));
                    v.push(El::Text(
                        Rect::new(card.x + pad, card.y + s(12), tw, s(22)),
                        c.name.clone(),
                        Font::Body,
                        Tone::Primary,
                    ));
                    let (line, tone) = self.channel_line(i, c);
                    v.push(El::Text(
                        Rect::new(card.x + pad, card.y + s(36), tw, s(20)),
                        line,
                        Font::Caption,
                        tone,
                    ));
                    y = card.bottom() + s(4);
                }
                y += s(m::CARD_GAP);
                // ---- rules
                let add = tr(l, "新增規則", "Add rule");
                v.push(El::Text(
                    Rect::new(x, y + s(5), cw, s(22)),
                    tr(l, "規則", "Rules").into(),
                    Font::BodyStrong,
                    Tone::Primary,
                ));
                // The page's action row (Tor ui-design §6.5): "+ 新增規則" as a flat button.
                let aw = widgets::flat_button_width(add, true, Font::Action, dpi, measure);
                v.push(El::Flat(
                    Rect::new(x + cw - aw, y + s(1), aw, s(m::FLAT_BUTTON_H)),
                    FwdHit::AddRule,
                    add.into(),
                    Some(widgets::GLYPH_ADD),
                    Font::Action,
                    on,
                ));
                y += s(40);
                v.push(El::Text(
                    Rect::new(x, y, cw, s(20)),
                    tr(
                        l,
                        "由上而下套用；勾了「停止」的規則符合後就不再看後面的規則。沒有符合的規則時，通知只存進通知中心並跳出桌面通知。",
                        "Applied top to bottom; a matching rule with \"stop\" ends the list. Without a matching rule a notification is only stored and shown.",
                    )
                    .into(),
                    Font::Caption,
                    Tone::Muted,
                ));
                y += s(28);
                let n = self.draft.rules.len();
                for (i, r) in self.draft.rules.iter().enumerate() {
                    let card = Rect::new(x, y, cw, s(64));
                    v.push(El::Card(card));
                    let cy = card.y + card.h / 2;
                    let toggle = crate::form::toggle_rect(card.right(), cy, dpi);
                    v.push(El::Toggle(toggle, FwdHit::RuleToggle(i), r.enabled, on));
                    let mut bx = toggle.x - s(16);
                    let fy = cy - s(m::FLAT_BUTTON_H) / 2;
                    for (hit, label) in [
                        (FwdHit::RuleDelete(i), tr(l, "刪除", "Delete")),
                        (FwdHit::RuleEdit(i), tr(l, "編輯", "Edit")),
                    ] {
                        let w = crate::form::flat_w(measure, label, dpi);
                        bx -= w;
                        v.push(El::Subtle(
                            Rect::new(bx, fy, w, s(m::FLAT_BUTTON_H)),
                            hit,
                            label.into(),
                            on,
                        ));
                        bx -= s(4);
                    }
                    // Move down / up: tool icon buttons (Tor ui-design §6.5).
                    for (hit, glyph, enabled) in [
                        (FwdHit::RuleDown(i), GLYPH_DOWN, on && i + 1 < n),
                        (FwdHit::RuleUp(i), GLYPH_UP, on && i > 0),
                    ] {
                        bx -= s(28);
                        v.push(El::Icon(Rect::new(bx, fy, s(28), s(28)), hit, glyph, enabled));
                        bx -= s(4);
                    }
                    let tw = (bx - card.x - pad).max(s(80));
                    v.push(El::Text(
                        Rect::new(card.x + pad, card.y + s(12), tw, s(22)),
                        format!("{}. {}", i + 1, r.name),
                        Font::Body,
                        Tone::Primary,
                    ));
                    v.push(El::Text(
                        Rect::new(card.x + pad, card.y + s(36), tw, s(20)),
                        self.rule_line(r),
                        Font::Caption,
                        Tone::Secondary,
                    ));
                    y = card.bottom() + s(4);
                }
                y += s(m::CARD_GAP);
                // ---- apply
                let apply = tr(l, "套用（需要系統管理員）", "Apply (administrator)");
                let dirty = self.dirty();
                let bh = s(m::BUTTON_H);
                let a = Rect::new(x, y, bw(apply), bh);
                v.push(El::Button(a, FwdHit::Apply, apply.into(), true, on && dirty));
                let revert = tr(l, "還原", "Revert");
                let rv = Rect::new(a.right() + s(8), y, bw(revert).max(s(120)), bh);
                v.push(El::Button(rv, FwdHit::Revert, revert.into(), false, usable && dirty));
                let failed: u64 = self
                    .saved
                    .as_ref()
                    .map(|s| s.status.channels.iter().map(|c| c.failed).sum())
                    .unwrap_or(0);
                if failed > 0 {
                    let retry = tr(l, "重送失敗的通知", "Retry failed");
                    v.push(El::Button(
                        Rect::new(x + cw - bw(retry), y, bw(retry), bh),
                        FwdHit::RetryFailed,
                        retry.into(),
                        false,
                        usable,
                    ));
                }
                y = a.bottom() + s(8);
                let (note, tone) = if self.busy {
                    (tr(l, "套用中…", "Applying…").to_string(), Tone::Caution)
                } else if !self.connected {
                    (
                        tr(l, "未連線到服務", "Not connected to the service").to_string(),
                        Tone::Muted,
                    )
                } else {
                    match &self.result {
                        Some(Ok(_)) => (tr(l, "已套用", "Applied").to_string(), Tone::Ok),
                        Some(Err(e)) => (e.clone(), Tone::Err),
                        None if dirty => (
                            tr(l, "有尚未套用的變更", "Unapplied changes").to_string(),
                            Tone::Caution,
                        ),
                        None => (String::new(), Tone::Muted),
                    }
                };
                v.push(El::Text(Rect::new(x, y, cw, s(20)), note, Font::Caption, tone));
                y += s(24);
                let notice = &self.failure.notice;
                let text = operation_failed_text(l, notice.last());
                y = notice_row(&mut v, (x, y, cw), 0, notice, text, None, now, (dpi, measure));
                y += notice.part(s(4), now);
            }
        }
        (v, y + s(16))
    }

    /// The rule editor as a dialog box at `y`; returns the y below it.
    #[allow(clippy::too_many_arguments)]
    fn rule_editor(
        &self,
        v: &mut Vec<El>,
        x: i32,
        y: i32,
        cw: i32,
        index: Option<usize>,
        draft: &Rule,
        hours_on: &bool,
        dpi: u32,
        measure: &dyn Measure,
    ) -> i32 {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let bw = |t: &str| measure.text_width(t, Font::Body) + s(28);
        let title = match index {
            Some(_) => tr(l, "編輯規則", "Edit rule"),
            None => tr(l, "新增規則", "New rule"),
        };
        let top = y;
        let slot = v.len();
        v.push(El::Dialog(Rect::new(x, top, cw, s(10))));
        v.push(El::Text(
            Rect::new(x + s(24), top + s(22), cw - s(48), s(28)),
            title.into(),
            Font::Section,
            Tone::Primary,
        ));
        let pad = s(24);
        let card = Rect::new(x, top + s(40), cw, s(32 + 6 * 64 + 8));
        let cx = card.x + pad;
        let mut ry = card.y + s(32);
        v.push(El::Label(
            Rect::new(cx, ry, s(300), s(32)),
            tr(l, "名稱", "Name").into(),
        ));
        v.push(El::Input(Rect::new(cx, ry, s(260), s(32)), Field::Name, ""));
        // Severity: a drop-down (its menu is added by `dialog`, above everything).
        v.push(El::Label(
            Rect::new(cx + s(280), ry, s(300), s(32)),
            tr(l, "嚴重度至少", "Severity at least").into(),
        ));
        // A 28-high drop-down (Tor ui-design §6.3), centred on the 32-high input row.
        v.push(El::Trigger(
            Rect::new(cx + s(280), ry + s(2), s(180), s(28)),
            FwdHit::LevelMenu,
            level_label(l, draft.when.min_severity).into(),
            self.level_menu,
        ));
        ry += s(64);
        v.push(El::Label(
            Rect::new(cx, ry, s(400), s(32)),
            tr(l, "來源（都不選＝全部）", "Sources (none = all)").into(),
        ));
        for (k, src) in SOURCES.iter().enumerate() {
            let r = Rect::new(cx + k as i32 * s(92), ry, s(86), s(32));
            v.push(El::Button(
                r,
                FwdHit::Source(k),
                source_label(l, *src).into(),
                draft.when.sources.contains(src),
                true,
            ));
        }
        // The three text conditions, one under the other.
        let tw = (cw - 2 * pad).min(s(560));
        for (field, label, ph) in [
            (
                Field::Origin,
                tr(l, "傳送者包含（留空＝全部）", "Sender contains (empty = all)"),
                "192.168.137.92",
            ),
            (
                Field::Keywords,
                tr(
                    l,
                    "包含任一關鍵字（逗號分隔；留空＝全部）",
                    "Any of these words (comma separated; empty = all)",
                ),
                "",
            ),
            (
                Field::Exclude,
                tr(l, "排除含這些字的（留空＝不排除）", "Not if it contains (empty = none)"),
                "",
            ),
        ] {
            ry += s(64);
            v.push(El::Label(Rect::new(cx, ry, tw, s(32)), label.into()));
            v.push(El::Input(Rect::new(cx, ry, tw, s(32)), field, ph));
        }
        // "啟用定時執行": a card whose switch opens the time and the days.
        ry += s(52);
        let sub = Rect::new(cx, ry, cw - 2 * pad, if *hours_on { s(110) } else { s(48) });
        v.push(El::Card(sub));
        v.push(El::Text(
            Rect::new(sub.x + s(14), sub.y + s(13), s(300), s(22)),
            tr(l, "啟用定時執行", "Only at certain times").into(),
            Font::Body,
            Tone::Primary,
        ));
        v.push(El::Toggle(
            Rect::new(sub.right() - s(14) - s(40), sub.y + s(14), s(40), s(20)),
            FwdHit::Hours,
            *hours_on,
            true,
        ));
        if *hours_on {
            let iy = sub.y + s(62);
            v.push(El::Label(
                Rect::new(sub.x + s(14), iy, s(100), s(32)),
                tr(l, "從", "From").into(),
            ));
            v.push(El::Input(
                Rect::new(sub.x + s(14), iy, s(80), s(32)),
                Field::HoursFrom,
                "22:00",
            ));
            v.push(El::Label(
                Rect::new(sub.x + s(104), iy, s(100), s(32)),
                tr(l, "到", "To").into(),
            ));
            v.push(El::Input(
                Rect::new(sub.x + s(104), iy, s(80), s(32)),
                Field::HoursTo,
                "07:00",
            ));
            let days = draft.when.hours.map(|h| h.days).unwrap_or([true; 7]);
            let names = match l {
                Lang::Zh => ["一", "二", "三", "四", "五", "六", "日"],
                Lang::En => ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"],
                Lang::Ja => ["月", "火", "水", "木", "金", "土", "日"],
            };
            for (k, name) in names.iter().enumerate() {
                let r = Rect::new(sub.x + s(204) + k as i32 * s(44), iy, s(40), s(32));
                v.push(El::Button(r, FwdHit::Day(k), (*name).into(), days[k], true));
            }
        }
        ry = sub.bottom() + s(36);
        v.push(El::Label(
            Rect::new(cx, ry, s(400), s(32)),
            tr(l, "轉發到", "Forward to").into(),
        ));
        if self.draft.channels.is_empty() {
            v.push(El::Text(
                Rect::new(cx, ry + s(6), s(500), s(20)),
                tr(l, "尚無通道（先新增通道）", "No channels yet").into(),
                Font::Caption,
                Tone::Muted,
            ));
        }
        let mut bx = cx;
        for (k, c) in self.draft.channels.iter().enumerate() {
            let w = bw(&c.name).max(s(64));
            let r = Rect::new(bx, ry, w, s(32));
            v.push(El::Button(
                r,
                FwdHit::Target(k),
                c.name.clone(),
                draft.then.forward.contains(&c.id),
                c.enabled,
            ));
            bx += w + s(6);
        }
        ry += s(64);
        let mut tx = cx;
        for (hit, label, val) in [
            (
                FwdHit::Toast,
                tr(l, "桌面通知", "Desktop notification"),
                draft.then.toast,
            ),
            (FwdHit::MarkRead, tr(l, "標為已讀", "Mark read"), draft.then.mark_read),
            (FwdHit::Archive, tr(l, "封存", "Archive"), draft.then.archive),
            (FwdHit::Stop, tr(l, "停止後續規則", "Stop here"), draft.then.stop),
        ] {
            v.push(El::Label(Rect::new(tx, ry, s(140), s(32)), label.into()));
            v.push(El::Toggle(Rect::new(tx, ry + s(6), s(40), s(20)), hit, val, true));
            tx += s(150);
        }
        let _ = card;
        // What "done" does (or the problem), then Done / Cancel centred.
        let mut y = ry + s(48);
        let note = match &self.error {
            Some(e) => (e.clone(), Tone::Err),
            None => (
                tr(
                    l,
                    "「完成」只更新草稿；按頁面下方的「套用」才會儲存。",
                    "\"Done\" only updates the draft; press \"Apply\" at the bottom of the page to save.",
                )
                .into(),
                Tone::Muted,
            ),
        };
        v.push(El::Text(
            Rect::new(cx, y, cw - 2 * pad, s(20)),
            note.0,
            Font::Caption,
            note.1,
        ));
        y += s(36);
        // Done (primary) on the left, Cancel (standard) the same width (Tor ui-design §6.5).
        let done = tr(l, "完成", "Done");
        let cancel = tr(l, "取消", "Cancel");
        let w = bw(done).max(bw(cancel)).max(s(120));
        let bx = x + (cw - 2 * w - s(8)) / 2;
        v.push(El::Button(
            Rect::new(bx, y, w, s(m::BUTTON_H)),
            FwdHit::Done,
            done.into(),
            true,
            true,
        ));
        v.push(El::Button(
            Rect::new(bx + w + s(8), y, w, s(m::BUTTON_H)),
            FwdHit::Cancel,
            cancel.into(),
            false,
            true,
        ));
        y += s(m::BUTTON_H) + s(20);
        v[slot] = El::Dialog(Rect::new(x, top, cw, y - top));
        y + s(12)
    }

    /// The channel editor as a card at `y` (new channel: under the list's header; an
    /// existing one: where its card was). Returns the y below it.
    #[allow(clippy::too_many_arguments)]
    fn channel_editor(
        &self,
        v: &mut Vec<El>,
        x: i32,
        y: i32,
        cw: i32,
        index: Option<usize>,
        draft: &Channel,
        dpi: u32,
        measure: &dyn Measure,
    ) -> i32 {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let title = match index {
            Some(_) => tr(l, "編輯通道", "Edit channel"),
            None => tr(l, "新增通道", "New channel"),
        };
        // A dialog box (doc §10): its height is set once the buttons are placed.
        let top = y;
        let slot = v.len();
        v.push(El::Dialog(Rect::new(x, top, cw, s(10))));
        v.push(El::Text(
            Rect::new(x + s(24), top + s(22), cw - s(48), s(28)),
            title.into(),
            Font::Section,
            Tone::Primary,
        ));
        let pad = s(24);
        let new = index.is_none();
        let rows = self.channel_rows(draft) + if new { 64 } else { 0 };
        let card = Rect::new(x, top + s(40), cw, s(rows));
        let cx = card.x + pad;
        let mut ry = card.y + s(32);
        let row = |ry: &mut i32| {
            *ry += s(64);
        };
        if new {
            v.push(El::Label(
                Rect::new(cx, ry, s(300), s(32)),
                tr(l, "類型", "Type").into(),
            ));
            // One choice of six: a pill segmented control (Tor ui-design §6.2).
            let items: Vec<(FwdHit, String, bool)> = KINDS
                .iter()
                .enumerate()
                .map(|(k, name)| {
                    (
                        FwdHit::Kind(k),
                        kind_label(l, name).to_string(),
                        draft.kind.type_name() == *name,
                    )
                })
                .collect();
            v.push(segments(cx, ry + s(2), &items, dpi, measure));
            row(&mut ry);
        }
        v.push(El::Label(
            Rect::new(cx, ry, s(300), s(32)),
            tr(l, "名稱", "Name").into(),
        ));
        v.push(El::Input(Rect::new(cx, ry, s(260), s(32)), Field::Name, ""));
        row(&mut ry);
        let secret_set = self.secret_stored(&draft.id);
        let keep = |zh: &'static str, en: &'static str| -> String {
            match (secret_set, l) {
                (true, Lang::Zh) => format!("{zh}（已設定；留空＝不變更）"),
                (true, Lang::En) => format!("{en} (set; empty = keep)"),
                (true, Lang::Ja) => format!("{}（設定済み、空欄＝変更しない）", tr(l, zh, en)),
                (false, _) => tr(l, zh, en).to_string(),
            }
        };
        let hint = |v: &mut Vec<El>, ry: i32, text: &str| {
            v.push(El::Text(
                Rect::new(cx, ry - s(26), card.w - 2 * pad, s(20)),
                text.into(),
                Font::Caption,
                Tone::Muted,
            ));
        };
        match &draft.kind {
            ChannelKind::Email {
                security, verify_tls, ..
            } => {
                v.push(El::Label(
                    Rect::new(cx, ry, s(300), s(32)),
                    tr(l, "SMTP 伺服器", "SMTP server").into(),
                ));
                v.push(El::Input(
                    Rect::new(cx, ry, s(260), s(32)),
                    Field::Host,
                    "smtp.gmail.com",
                ));
                v.push(El::Label(
                    Rect::new(cx + s(280), ry, s(100), s(32)),
                    tr(l, "埠", "Port").into(),
                ));
                v.push(El::Input(Rect::new(cx + s(280), ry, s(90), s(32)), Field::Port, ""));
                v.push(El::Label(
                    Rect::new(cx + s(390), ry, s(200), s(32)),
                    tr(l, "安全連線", "Encryption").into(),
                ));
                let items: Vec<(FwdHit, String, bool)> = SmtpSecurity::ALL
                    .iter()
                    .map(|sec| {
                        let label = match sec {
                            SmtpSecurity::None => tr(l, "無", "None"),
                            SmtpSecurity::StartTls => "STARTTLS",
                            SmtpSecurity::Tls => "SSL/TLS",
                        };
                        (FwdHit::Security(*sec), label.to_string(), security == sec)
                    })
                    .collect();
                v.push(segments(cx + s(390), ry + s(2), &items, dpi, measure));
                row(&mut ry);
                v.push(El::Label(
                    Rect::new(cx, ry, s(300), s(32)),
                    tr(l, "帳號（留空＝不登入）", "User (empty = no login)").into(),
                ));
                v.push(El::Input(Rect::new(cx, ry, s(260), s(32)), Field::User, ""));
                v.push(El::Label(
                    Rect::new(cx + s(280), ry, s(400), s(32)),
                    keep("密碼", "Password"),
                ));
                v.push(El::Input(Rect::new(cx + s(280), ry, s(260), s(32)), Field::Secret, ""));
                let tg = Rect::new(cx + s(560), ry + s(6), s(40), s(20));
                v.push(El::Label(
                    Rect::new(cx + s(560), ry, s(200), s(32)),
                    tr(l, "驗證伺服器憑證", "Check certificate").into(),
                ));
                v.push(El::Toggle(tg, FwdHit::VerifyTls, *verify_tls, true));
                row(&mut ry);
                v.push(El::Label(
                    Rect::new(cx, ry, s(300), s(32)),
                    tr(l, "寄件者", "From").into(),
                ));
                v.push(El::Input(
                    Rect::new(cx, ry, s(260), s(32)),
                    Field::From,
                    "nas@example.com",
                ));
                v.push(El::Label(
                    Rect::new(cx + s(280), ry, s(400), s(32)),
                    tr(l, "收件者（逗號分隔）", "To (comma separated)").into(),
                ));
                v.push(El::Input(Rect::new(cx + s(280), ry, s(380), s(32)), Field::To, ""));
                row(&mut ry);
                hint(
                    v,
                    ry,
                    tr(
                        l,
                        "家用郵件伺服器若用自簽憑證，請關閉「驗證伺服器憑證」。",
                        "Turn off the certificate check for a home server with a self-signed certificate.",
                    ),
                );
                // Gmail: how to, with the pages to open.
                let gy = ry - s(2);
                let lines = [
                    tr(
                        l,
                        "Gmail：先在 Google 帳戶開啟「兩步驟驗證」，再建立「應用程式密碼」（16 碼）。",
                        "Gmail: turn on 2-Step Verification, then create an app password (16 characters).",
                    ),
                    tr(
                        l,
                        "密碼欄填應用程式密碼（只顯示一次，空格可省略）；一般的 Google 密碼無法登入。",
                        "Use it as the password (shown once; spaces optional); your normal password will not work.",
                    ),
                    tr(
                        l,
                        "伺服器 smtp.gmail.com，埠 587＋STARTTLS（或 465＋SSL/TLS）。",
                        "Server smtp.gmail.com, port 587 + STARTTLS (or 465 + SSL/TLS).",
                    ),
                    tr(
                        l,
                        "帳號與寄件者都填完整的 Gmail 位址。",
                        "User and from: your full Gmail address.",
                    ),
                    tr(
                        l,
                        "公司或學校帳號找不到「應用程式密碼」時，代表管理員已停用。",
                        "Work or school accounts without \"App passwords\": the administrator turned it off.",
                    ),
                ];
                for (i, t) in lines.iter().enumerate() {
                    v.push(El::Text(
                        Rect::new(cx, gy + i as i32 * s(20), card.w - 2 * pad, s(20)),
                        (*t).into(),
                        Font::Caption,
                        Tone::Secondary,
                    ));
                }
                let by = gy + s(lines.len() as i32 * 20 + 8);
                let mut bx = cx;
                for (hit, label) in [
                    (FwdHit::GmailPreset, tr(l, "套用 Gmail 設定", "Use Gmail settings")),
                    (FwdHit::Link(0), tr(l, "建立應用程式密碼 ↗", "Create an app password ↗")),
                    (FwdHit::Link(1), tr(l, "Google 說明 ↗", "Google help ↗")),
                ] {
                    // Help and preset links are flat text buttons (Tor ui-design §6.5).
                    let w = crate::form::flat_w(measure, label, dpi);
                    v.push(El::Flat(
                        Rect::new(bx, by, w, s(m::FLAT_BUTTON_H)),
                        hit,
                        label.into(),
                        None,
                        Font::Body,
                        true,
                    ));
                    bx += w + s(4);
                }
            }
            ChannelKind::Telegram { .. } => {
                v.push(El::Label(
                    Rect::new(cx, ry, s(400), s(32)),
                    keep("Bot token", "Bot token"),
                ));
                v.push(El::Input(
                    Rect::new(cx, ry, s(380), s(32)),
                    Field::Secret,
                    "123456:ABC…",
                ));
                v.push(El::Label(Rect::new(cx + s(400), ry, s(300), s(32)), "Chat ID".into()));
                v.push(El::Input(
                    Rect::new(cx + s(400), ry, s(200), s(32)),
                    Field::ChatId,
                    "123456789",
                ));
                row(&mut ry);
                hint(v, ry, tr(l, "用 @BotFather 建立 bot 取得 token；先傳一則訊息給 bot，再用 @userinfobot 查自己的 chat id（頻道用 @頻道名稱）。", "Create a bot with @BotFather; message it once, then get your chat id from @userinfobot (channels: @name)."));
            }
            ChannelKind::Discord {} => {
                v.push(El::Label(
                    Rect::new(cx, ry, s(500), s(32)),
                    keep("Webhook 網址", "Webhook URL"),
                ));
                v.push(El::Input(
                    Rect::new(cx, ry, s(600), s(32)),
                    Field::Secret,
                    "https://discord.com/api/webhooks/…",
                ));
                row(&mut ry);
                hint(v, ry, tr(l, "Discord 頻道 → 編輯頻道 → 整合 → Webhook → 複製網址。網址含權杖，存在加密庫。", "Channel settings → Integrations → Webhooks → copy URL. It holds a token and is stored encrypted."));
            }
            ChannelKind::Ntfy { .. } => {
                v.push(El::Label(
                    Rect::new(cx, ry, s(300), s(32)),
                    tr(l, "伺服器", "Server").into(),
                ));
                v.push(El::Input(
                    Rect::new(cx, ry, s(300), s(32)),
                    Field::Server,
                    "https://ntfy.sh",
                ));
                v.push(El::Label(
                    Rect::new(cx + s(320), ry, s(300), s(32)),
                    tr(l, "主題", "Topic").into(),
                ));
                v.push(El::Input(Rect::new(cx + s(320), ry, s(220), s(32)), Field::Topic, ""));
                row(&mut ry);
                v.push(El::Label(
                    Rect::new(cx, ry, s(400), s(32)),
                    keep("存取權杖（選填）", "Access token (optional)"),
                ));
                v.push(El::Input(Rect::new(cx, ry, s(300), s(32)), Field::Secret, "tk_…"));
                row(&mut ry);
                hint(v, ry, tr(l, "公開的 ntfy.sh 主題任何人都能訂閱，請用不易猜到的主題名稱，或自架伺服器並設權杖。", "Anyone can subscribe to a public ntfy.sh topic: pick a hard-to-guess name, or self-host with a token."));
            }
            ChannelKind::Pushover { .. } => {
                v.push(El::Label(
                    Rect::new(cx, ry, s(400), s(32)),
                    keep("應用程式權杖", "Application token"),
                ));
                v.push(El::Input(Rect::new(cx, ry, s(320), s(32)), Field::Secret, ""));
                v.push(El::Label(
                    Rect::new(cx + s(340), ry, s(300), s(32)),
                    tr(l, "使用者金鑰", "User key").into(),
                ));
                v.push(El::Input(Rect::new(cx + s(340), ry, s(320), s(32)), Field::UserKey, ""));
                row(&mut ry);
            }
            ChannelKind::Webhook { .. } => {
                v.push(El::Label(Rect::new(cx, ry, s(300), s(32)), tr(l, "網址", "URL").into()));
                v.push(El::Input(Rect::new(cx, ry, s(600), s(32)), Field::Url, "https://…"));
                row(&mut ry);
                v.push(El::Label(
                    Rect::new(cx, ry, s(400), s(32)),
                    keep("Bearer 權杖（選填）", "Bearer token (optional)"),
                ));
                v.push(El::Input(Rect::new(cx, ry, s(320), s(32)), Field::Secret, ""));
                row(&mut ry);
                hint(
                    v,
                    ry,
                    tr(
                        l,
                        "以 JSON POST：id、received_at、source、origin、severity、title、subject、message、tags。",
                        "JSON POST: id, received_at, source, origin, severity, title, subject, message, tags.",
                    ),
                );
            }
        }
        // A test with what is in the boxes now (before "done" and "apply"), its outcome
        // beside it; then what "done" does (or the problem); then Done / Cancel centred.
        let bw = |t: &str| measure.text_width(t, Font::Body) + s(28);
        // Below whatever the kind put in (not a fixed row count).
        let content_bottom = v[slot + 1..]
            .iter()
            .filter_map(|e| match e {
                El::Text(r, ..)
                | El::Button(r, ..)
                | El::Subtle(r, ..)
                | El::Flat(r, ..)
                | El::Segments(r, ..)
                | El::Input(r, ..)
                | El::Toggle(r, ..) => Some(r.bottom()),
                _ => None,
            })
            .max()
            .unwrap_or(card.bottom());
        let mut y = content_bottom + s(20);
        let label = tr(l, "傳送測試訊息", "Send a test message");
        let busy = self.tests.get(&draft.id) == Some(&TestState::Busy);
        let tb = Rect::new(cx, y, bw(label), s(m::BUTTON_H));
        v.push(El::Button(tb, FwdHit::EditorTest, label.into(), false, !busy));
        let shown = match self.tests.get(&draft.id) {
            Some(TestState::Busy) => Some((tr(l, "測試中…", "Testing…").to_string(), Tone::Caution)),
            Some(TestState::Done(Ok(()))) => Some((tr(l, "測試訊息已送出", "Test message sent").to_string(), Tone::Ok)),
            Some(TestState::Done(Err(e))) => Some((format!("{}{e}", tr(l, "測試失敗：", "Test failed: ")), Tone::Err)),
            None => None,
        };
        if let Some((t, tone)) = shown {
            v.push(El::Text(
                Rect::new(
                    tb.right() + s(12),
                    y + s(6),
                    (x + cw - pad) - (tb.right() + s(12)),
                    s(20),
                ),
                t,
                Font::Caption,
                tone,
            ));
        }
        y = tb.bottom() + s(12);
        let note = match &self.error {
            Some(e) => (e.clone(), Tone::Err),
            None => (
                tr(
                    l,
                    "「完成」只更新草稿；按頁面下方的「套用」才會儲存。",
                    "\"Done\" only updates the draft; press \"Apply\" at the bottom of the page to save.",
                )
                .into(),
                Tone::Muted,
            ),
        };
        v.push(El::Text(
            Rect::new(cx, y, cw - 2 * pad, s(20)),
            note.0,
            Font::Caption,
            note.1,
        ));
        y += s(36);
        // Done (primary) on the left, Cancel (standard) the same width (Tor ui-design §6.5).
        let done = tr(l, "完成", "Done");
        let cancel = tr(l, "取消", "Cancel");
        let w = bw(done).max(bw(cancel)).max(s(120));
        let bx = x + (cw - 2 * w - s(8)) / 2;
        v.push(El::Button(
            Rect::new(bx, y, w, s(m::BUTTON_H)),
            FwdHit::Done,
            done.into(),
            true,
            true,
        ));
        v.push(El::Button(
            Rect::new(bx + w + s(8), y, w, s(m::BUTTON_H)),
            FwdHit::Cancel,
            cancel.into(),
            false,
            true,
        ));
        y += s(m::BUTTON_H) + s(20);
        v[slot] = El::Dialog(Rect::new(x, top, cw, y - top));
        y + s(12)
    }

    fn channel_rows(&self, c: &Channel) -> i32 {
        let rows = match c.kind {
            ChannelKind::Email { .. } => 6,
            ChannelKind::Telegram { .. } | ChannelKind::Discord {} => 3,
            ChannelKind::Ntfy { .. } | ChannelKind::Webhook { .. } => 4,
            ChannelKind::Pushover { .. } => 2,
        };
        32 + rows * 64 - 16
    }

    fn channel_line(&self, i: usize, c: &Channel) -> (String, Tone) {
        let l = self.lang;
        let target = match &c.kind {
            ChannelKind::Email { host, to, .. } => format!("{} → {}", host, to.join(", ")),
            ChannelKind::Telegram { chat_id } => format!("chat {chat_id}"),
            ChannelKind::Discord {} => "webhook".into(),
            ChannelKind::Ntfy { server, topic } => format!("{}/{topic}", server.trim_end_matches('/')),
            ChannelKind::Pushover { .. } => "pushover.net".into(),
            ChannelKind::Webhook { url } => url.clone(),
        };
        let head = format!("{} · {target}", kind_label(l, c.kind.type_name()));
        if let Some(t) = self.tests.get(&c.id) {
            return match t {
                TestState::Busy => (format!("{head} · {}", tr(l, "測試中…", "Testing…")), Tone::Caution),
                TestState::Done(Ok(())) => (
                    format!("{head} · {}", tr(l, "測試訊息已送出", "Test message sent")),
                    Tone::Ok,
                ),
                TestState::Done(Err(e)) => (format!("{}{e}", tr(l, "測試失敗：", "Test failed: ")), Tone::Err),
            };
        }
        if !self.testable(i) && self.saved.is_some() && c.enabled {
            let unsaved = !self
                .saved
                .as_ref()
                .is_some_and(|s| s.config.channels.iter().any(|x| x.id == c.id));
            if unsaved
                || self.secrets.contains_key(&c.id)
                || self.saved.as_ref().is_some_and(|s| !s.config.channels.contains(c))
            {
                return (
                    format!("{head} · {}", tr(l, "尚未套用", "not applied yet")),
                    Tone::Caution,
                );
            }
        }
        match self.status(&c.id) {
            Some(st) => {
                let mut text = match l {
                    Lang::Zh => format!("{head} · 已送 {}、排隊 {}、失敗 {}", st.sent, st.pending, st.failed),
                    Lang::En => format!("{head} · {} sent, {} queued, {} failed", st.sent, st.pending, st.failed),
                    Lang::Ja => format!("{head} · 送信 {}、待機 {}、失敗 {}", st.sent, st.pending, st.failed),
                };
                if c.kind.secret_required() && !st.secret_set {
                    text.push_str(tr(l, " · 尚未設定密碼／權杖", " · secret not set"));
                    return (text, Tone::Caution);
                }
                match &st.last_error {
                    Some(e) => (format!("{text} · {e}"), Tone::Err),
                    None => (text, Tone::Secondary),
                }
            }
            None => (head, Tone::Secondary),
        }
    }

    fn rule_line(&self, r: &Rule) -> String {
        let l = self.lang;
        let mut parts = vec![if r.when.min_severity == Severity::Debug {
            tr(l, "任何嚴重度", "any severity").to_string()
        } else {
            format!(
                "{}≥{}",
                tr(l, "嚴重度", "severity "),
                level_label(l, r.when.min_severity)
            )
        }];
        // Nothing chosen means everything: said so, not left out.
        if r.when.sources.is_empty() {
            parts.push(tr(l, "全部來源", "all sources").into());
        } else {
            parts.push(
                r.when
                    .sources
                    .iter()
                    .map(|s| source_label(l, *s))
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
        if r.when.keywords.is_empty() {
            parts.push(tr(l, "任何內容", "any text").into());
        } else {
            parts.push(format!("「{}」", r.when.keywords.join("／")));
        }
        if !r.when.exclude.is_empty() {
            parts.push(format!("{}「{}」", tr(l, "排除", "not "), r.when.exclude.join("／")));
        }
        if !r.when.origin.is_empty() {
            parts.push(format!("{} {}", tr(l, "來自", "from"), r.when.origin));
        }
        if let Some(h) = r.when.hours {
            parts.push(format!("{}–{}", hhmm(h.from), hhmm(h.to)));
        }
        let names: Vec<String> = r
            .then
            .forward
            .iter()
            .map(|id| {
                self.draft
                    .channel(id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| id.clone())
            })
            .collect();
        let mut actions = Vec::new();
        if !names.is_empty() {
            actions.push(names.join("、"));
        }
        if !r.then.toast {
            actions.push(tr(l, "不跳通知", "no toast").into());
        }
        if r.then.mark_read {
            actions.push(tr(l, "標為已讀", "mark read").into());
        }
        if r.then.archive {
            actions.push(tr(l, "封存", "archive").into());
        }
        if r.then.stop {
            actions.push(tr(l, "停止", "stop").into());
        }
        if actions.is_empty() {
            actions.push(tr(l, "只存檔", "store only").into());
        }
        format!("{} → {}", parts.join(" · "), actions.join(" · "))
    }

    fn content_height(&self, panel: Rect, dpi: u32, measure: &dyn Measure) -> i32 {
        self.build(panel, dpi, measure).1
    }

    fn max_scroll(&self, panel: Rect, dpi: u32, measure: &dyn Measure) -> i32 {
        let vp = Self::viewport(panel, dpi);
        (self.content_height(panel, dpi, measure) - vp.bottom()).max(0)
    }

    fn bar(&self, panel: Rect, dpi: u32, measure: &dyn Measure) -> ScrollBar {
        let vp = Self::viewport(panel, dpi);
        let s = |v| scale(v, dpi);
        ScrollBar {
            track: Rect::new(
                panel.right() - s(m::SCROLLBAR_W) - s(6),
                vp.y + s(4),
                s(m::SCROLLBAR_W) - s(2),
                vp.h - s(8),
            ),
            content: self.max_scroll(panel, dpi, measure) + vp.h,
            view: vp.h,
        }
    }

    pub fn wheel(&mut self, delta: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> bool {
        let before = self.scroll;
        self.scroll = (self.scroll - delta * scale(48, dpi) / 120).clamp(0, self.max_scroll(panel, dpi, measure));
        before != self.scroll
    }

    pub fn scroll_press(&mut self, y: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> bool {
        self.blur();
        let (off, grab) = self.bar(panel, dpi, measure).press(y, self.scroll, dpi);
        self.scroll = off;
        self.grab = Some(grab);
        true
    }

    pub fn scroll_drag(&mut self, y: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> bool {
        let Some(g) = self.grab else { return false };
        let before = self.scroll;
        self.scroll = self.bar(panel, dpi, measure).offset_at(y - g, dpi);
        before != self.scroll
    }

    pub fn release(&mut self) {
        self.grab = None;
    }

    /// The pointer was taken away: the thumb is let go. Returns whether it was held.
    pub fn cancel(&mut self) -> bool {
        self.grab.take().is_some()
    }

    #[cfg(test)]
    pub fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// A channel or rule dialog is open.
    pub fn has_dialog(&self) -> bool {
        self.editing != Editing::None
    }

    /// The channel editor as a dialog in window coordinates (it does not scroll), centred
    /// in the page.
    fn dialog(&self, panel: Rect, dpi: u32, measure: &dyn Measure) -> Option<Vec<El>> {
        let s = |v| scale(v, dpi);
        // As wide as the content (24 padding each side): no empty strip on the right.
        let want = match &self.editing {
            Editing::Rule { .. } => s(560 + 48),
            _ => s(760),
        };
        let w = want.min(panel.w - s(32)).max(s(300));
        let x = panel.x + (panel.w - w) / 2;
        let mut v = Vec::new();
        match &self.editing {
            Editing::None => return None,
            Editing::Channel { index, draft } => {
                self.channel_editor(&mut v, x, 0, w, *index, draft, dpi, measure);
            }
            Editing::Rule { index, draft, hours_on } => {
                self.rule_editor(&mut v, x, 0, w, *index, draft, hours_on, dpi, measure);
            }
        }
        let h = match v.first() {
            Some(El::Dialog(r)) => r.h,
            _ => 0,
        };
        let top = panel.y + ((panel.h - h) / 2).max(s(16));
        v.iter_mut().for_each(|e| e.shift(top));
        // The open severity drop-down, above everything in the dialog.
        if self.level_menu {
            if let (Some(anchor), Editing::Rule { draft, .. }) = (
                v.iter().find_map(|e| match e {
                    El::Trigger(r, FwdHit::LevelMenu, ..) => Some(*r),
                    _ => None,
                }),
                &self.editing,
            ) {
                let items: Vec<String> = LEVELS
                    .iter()
                    .map(|lv| level_label(self.lang, *lv).to_string())
                    .collect();
                let sel = LEVELS.iter().position(|lv| *lv == draft.when.min_severity).unwrap_or(0);
                // Opened "a while ago": rebuilt each frame, it must not replay its animation.
                let opened = std::time::Instant::now() - std::time::Duration::from_secs(1);
                let fl = nlm_fluent::flyout::Flyout::open(anchor, items, sel, panel, dpi, measure, opened);
                v.push(El::Menu(
                    Box::new(fl),
                    LEVELS.iter().map(|lv| FwdHit::Level(*lv)).collect(),
                ));
            }
        }
        Some(v)
    }

    fn input_rect(&self, f: Field, panel: Rect, dpi: u32, measure: &dyn Measure) -> Option<Rect> {
        // Dialog boxes are in window coordinates; page boxes scroll (the caller adds it).
        if let Some(d) = self.dialog(panel, dpi, measure) {
            return d.into_iter().find_map(|e| match e {
                El::Input(r, g, _) if g == f => Some(r.offset(0, self.scroll)),
                _ => None,
            });
        }
        self.build(panel, dpi, measure).0.into_iter().find_map(|e| match e {
            El::Input(r, g, _) if g == f => Some(r),
            _ => None,
        })
    }

    pub fn hit(&self, x: i32, y: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> Option<FwdHit> {
        // A dialog takes every click; outside its box nothing happens (the page is locked).
        if let Some(d) = self.dialog(panel, dpi, measure) {
            if !panel.contains(x, y) {
                return None;
            }
            return Some(Self::hit_els(&d, x, y, dpi, |f| self.input_enabled(f)).unwrap_or(FwdHit::Area));
        }
        if !Self::viewport(panel, dpi).contains(x, y) {
            return None;
        }
        let bar = self.bar(panel, dpi, measure);
        if bar.needed() && bar.hit_area(dpi).contains(x, y) {
            return Some(FwdHit::Scrollbar);
        }
        let y = y + self.scroll;
        let els = self.build(panel, dpi, measure).0;
        Some(Self::hit_els(&els, x, y, dpi, |f| self.input_enabled(f)).unwrap_or(FwdHit::Area))
    }

    fn hit_els(els: &[El], x: i32, y: i32, dpi: u32, enabled: impl Fn(Field) -> bool) -> Option<FwdHit> {
        let grow = scale(4, dpi);
        // An open drop-down takes the click; outside it, the click only closes it.
        if let Some((fl, acts)) = els.iter().find_map(|e| match e {
            El::Menu(fl, acts) => Some((fl, acts)),
            _ => None,
        }) {
            return Some(
                fl.item_at(x, y, dpi)
                    .and_then(|i| acts.get(i).copied())
                    .unwrap_or(FwdHit::LevelMenu),
            );
        }
        // Of a message line on its way in or out, only what is seen can be hit.
        let mut seen = true;
        let mut under = Vec::with_capacity(els.len());
        for e in els {
            match e {
                El::Reveal(clip, _) => seen = clip.contains(x, y),
                El::RevealEnd => seen = true,
                _ if seen => under.push(e),
                _ => {}
            }
        }
        for e in under.into_iter().rev() {
            match e {
                El::Trigger(r, h, ..) if r.contains(x, y) => return Some(*h),
                El::Input(r, f, _) if r.contains(x, y) => {
                    if *f == Field::Secret && TextInput::eye_rect(*r, dpi).contains(x, y) {
                        return Some(FwdHit::Reveal);
                    }
                    if enabled(*f) {
                        return Some(FwdHit::Input(*f));
                    }
                }
                El::Button(r, h, _, _, true)
                | El::Subtle(r, h, _, true)
                | El::Flat(r, h, _, _, _, true)
                | El::Icon(r, h, _, true)
                    if r.contains(x, y) =>
                {
                    return Some(*h)
                }
                El::Segments(_, segs) => {
                    if let Some(g) = segs.iter().find(|g| g.0.contains(x, y)) {
                        return Some(g.1);
                    }
                }
                El::Toggle(r, h, _, true) if r.inflate(grow).contains(x, y) => return Some(*h),
                _ => {}
            }
        }
        None
    }

    fn input_enabled(&self, f: Field) -> bool {
        match (&self.editing, f) {
            (Editing::Rule { hours_on, .. }, Field::HoursFrom | Field::HoursTo) => *hours_on,
            _ => true,
        }
    }

    // ------------------------------------------------------------------ input

    #[allow(clippy::too_many_arguments)]
    pub fn pointer_down(
        &mut self,
        hit: Option<FwdHit>,
        x: i32,
        shift: bool,
        panel: Rect,
        dpi: u32,
        measure: &dyn Measure,
    ) -> bool {
        match hit {
            Some(FwdHit::Input(f)) => {
                self.focus = Some(f);
                if let Some(r) = self.input_rect(f, panel, dpi, measure) {
                    if let Some(t) = self.inputs.get_mut(&f) {
                        t.click(x, r, shift, dpi, measure);
                    }
                }
                true
            }
            _ => self.blur(),
        }
    }

    pub fn drag(&mut self, f: Field, x: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> bool {
        if self.focus != Some(f) {
            return false;
        }
        let Some(r) = self.input_rect(f, panel, dpi, measure) else {
            return false;
        };
        if let Some(t) = self.inputs.get_mut(&f) {
            t.click(x, r, true, dpi, measure);
        }
        true
    }

    pub fn key(&mut self, k: &Key) -> KeyReply {
        let done = KeyReply {
            repaint: true,
            clipboard: None,
        };
        // Esc with no box focused closes the channel dialog (doc §10).
        if self.level_menu && matches!(k, Key::Escape) {
            self.level_menu = false;
            return done;
        }
        if self.focus.is_none() && matches!(k, Key::Escape) && self.editing != Editing::None {
            self.click(FwdHit::Cancel);
            return done;
        }
        let Some(f) = self.focus else {
            return KeyReply::default();
        };
        let Some(t) = self.inputs.get_mut(&f) else {
            return KeyReply::default();
        };
        match t.key(k) {
            Edit::Ignored => {
                if let Key::Tab { shift } = k {
                    // Next box in the editor's order.
                    let order = self.field_order();
                    if let Some(i) = order.iter().position(|x| *x == f) {
                        let n = order.len();
                        let j = if *shift { (i + n - 1) % n } else { (i + 1) % n };
                        self.focus = Some(order[j]);
                        if let Some(t) = self.inputs.get_mut(&order[j]) {
                            t.key(&Key::SelectAll);
                        }
                    }
                }
                done
            }
            Edit::Submit => {
                self.blur();
                done
            }
            Edit::Cancel => {
                self.blur();
                done
            }
            Edit::Clipboard(text, _) => KeyReply {
                repaint: true,
                clipboard: Some(text),
            },
            Edit::Moved | Edit::Changed => done,
        }
    }

    fn field_order(&self) -> Vec<Field> {
        use Field::*;
        let all = [
            Name, Host, Port, User, Secret, From, To, ChatId, Server, Topic, UserKey, Url, Origin, Keywords, Exclude,
            HoursFrom, HoursTo,
        ];
        all.into_iter()
            .filter(|f| self.inputs.contains_key(f) && self.input_enabled(*f))
            .collect()
    }

    pub fn click(&mut self, hit: FwdHit) {
        match hit {
            FwdHit::Area | FwdHit::Scrollbar | FwdHit::Input(_) => {}
            FwdHit::Reload => {
                if self.reading.can_retry() {
                    self.load();
                }
            }
            FwdHit::AddChannel => self.open_channel(None),
            FwdHit::AddRule => self.open_rule(None),
            FwdHit::ChannelEdit(i) => self.open_channel(Some(i)),
            FwdHit::RuleEdit(i) => self.open_rule(Some(i)),
            FwdHit::ChannelToggle(i) => {
                if let Some(c) = self.draft.channels.get_mut(i) {
                    c.enabled = !c.enabled;
                }
                self.result = None;
            }
            FwdHit::RuleToggle(i) => {
                if let Some(r) = self.draft.rules.get_mut(i) {
                    r.enabled = !r.enabled;
                }
                self.result = None;
            }
            FwdHit::ChannelDelete(i) => {
                if i < self.draft.channels.len() {
                    let c = self.draft.channels.remove(i);
                    for r in &mut self.draft.rules {
                        r.then.forward.retain(|x| *x != c.id);
                    }
                    // Its secret goes too (only if it had been saved).
                    let saved = self.saved.as_ref().is_some_and(|s| s.config.channel(&c.id).is_some());
                    if saved {
                        self.secrets.insert(c.id.clone(), None);
                    } else {
                        self.secrets.remove(&c.id);
                    }
                    self.tests.remove(&c.id);
                }
                self.result = None;
            }
            FwdHit::RuleDelete(i) => {
                if i < self.draft.rules.len() {
                    self.draft.rules.remove(i);
                }
                self.result = None;
            }
            FwdHit::RuleUp(i) if i > 0 && i < self.draft.rules.len() => self.draft.rules.swap(i, i - 1),
            FwdHit::RuleDown(i) if i + 1 < self.draft.rules.len() => self.draft.rules.swap(i, i + 1),
            FwdHit::RuleUp(_) | FwdHit::RuleDown(_) => {}
            FwdHit::ChannelTest(i) => {
                if let Some(c) = self.draft.channels.get(i).cloned() {
                    let typed = self.secrets.get(&c.id).cloned().flatten();
                    self.test_command(&c, typed);
                }
            }
            FwdHit::EditorTest => {
                if let Err(e) = self.read_editor() {
                    self.error = Some(e);
                    return;
                }
                self.error = None;
                let secret = self.input(Field::Secret);
                if let Editing::Channel { draft, .. } = &self.editing {
                    let c = draft.clone();
                    // Typed now, else typed earlier in this draft, else the stored one.
                    let typed = (!secret.is_empty())
                        .then_some(secret)
                        .or_else(|| self.secrets.get(&c.id).cloned().flatten());
                    self.test_command(&c, typed);
                }
            }
            FwdHit::RetryFailed => self
                .commands
                .push(UiCommand::Operate(Origin::Forward, Operation::RetryDeliveries)),
            FwdHit::Apply => {
                if self.dirty() && !self.busy && self.reading.settled() {
                    self.busy = true;
                    self.result = None;
                    let secrets: Vec<(String, Option<String>)> =
                        self.secrets.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    self.commands.push(UiCommand::ApplyConfig(
                        Origin::Forward,
                        Box::new(ConfigChange::Forward {
                            forward: self.draft.clone(),
                            secrets,
                        }),
                    ));
                }
            }
            FwdHit::Revert => {
                if let Some(s) = &self.saved {
                    self.draft = s.config.clone();
                }
                self.secrets.clear();
                self.result = None;
            }
            FwdHit::Reveal => {
                if let Some(t) = self.inputs.get_mut(&Field::Secret) {
                    t.toggle_reveal();
                }
            }
            FwdHit::Done => self.finish(),
            FwdHit::Cancel => {
                self.level_menu = false;
                self.editing = Editing::None;
                self.inputs.clear();
                self.focus = None;
                self.error = None;
            }
            FwdHit::Kind(k) => {
                // Keep what was typed in the common boxes.
                let name = self.input(Field::Name);
                if let Editing::Channel { draft, .. } = &mut self.editing {
                    draft.kind = new_kind(k);
                    let mut fields = Self::channel_fields(draft);
                    if let Some(f) = fields.iter_mut().find(|f| f.0 == Field::Name) {
                        f.1 = name;
                    }
                    self.set_inputs(&fields);
                }
            }
            FwdHit::Security(sec) => {
                let port = self.input(Field::Port);
                if let Editing::Channel {
                    draft:
                        Channel {
                            kind: ChannelKind::Email { security, .. },
                            ..
                        },
                    ..
                } = &mut self.editing
                {
                    // The usual port follows unless a custom one was typed.
                    let usual = |s: SmtpSecurity| match s {
                        SmtpSecurity::None => "25",
                        SmtpSecurity::StartTls => "587",
                        SmtpSecurity::Tls => "465",
                    };
                    let follow = port.is_empty() || port == usual(*security);
                    *security = sec;
                    if follow {
                        if let Some(t) = self.inputs.get_mut(&Field::Port) {
                            t.set_text(usual(sec));
                        }
                    }
                }
            }
            FwdHit::LevelMenu => self.level_menu = !self.level_menu,
            FwdHit::GmailPreset => {
                if let Editing::Channel {
                    draft:
                        Channel {
                            kind:
                                ChannelKind::Email {
                                    security, verify_tls, ..
                                },
                            ..
                        },
                    ..
                } = &mut self.editing
                {
                    *security = SmtpSecurity::StartTls;
                    *verify_tls = true;
                    let user = self.input(Field::User);
                    for (f, text) in [
                        (Field::Host, "smtp.gmail.com".to_string()),
                        (Field::Port, "587".to_string()),
                    ] {
                        if let Some(t) = self.inputs.get_mut(&f) {
                            t.set_text(&text);
                        }
                    }
                    if self.input(Field::From).trim().is_empty() && user.contains('@') {
                        if let Some(t) = self.inputs.get_mut(&Field::From) {
                            t.set_text(&user);
                        }
                    }
                }
            }
            FwdHit::Link(i) => {
                if let Some(u) = LINKS.get(i) {
                    self.commands.push(UiCommand::OpenUrl((*u).to_string()));
                }
            }
            FwdHit::VerifyTls => {
                if let Editing::Channel {
                    draft:
                        Channel {
                            kind: ChannelKind::Email { verify_tls, .. },
                            ..
                        },
                    ..
                } = &mut self.editing
                {
                    *verify_tls = !*verify_tls;
                }
            }
            FwdHit::Level(lv) => {
                self.level_menu = false;
                if let Editing::Rule { draft, .. } = &mut self.editing {
                    draft.when.min_severity = lv;
                }
            }
            FwdHit::Source(k) => {
                if let Editing::Rule { draft, .. } = &mut self.editing {
                    let s = SOURCES[k];
                    if let Some(i) = draft.when.sources.iter().position(|x| *x == s) {
                        draft.when.sources.remove(i);
                    } else {
                        draft.when.sources.push(s);
                    }
                }
            }
            FwdHit::Hours => {
                if let Editing::Rule { hours_on, .. } = &mut self.editing {
                    *hours_on = !*hours_on;
                }
            }
            FwdHit::Day(k) => {
                if let Editing::Rule { draft, .. } = &mut self.editing {
                    if let Some(h) = &mut draft.when.hours {
                        h.days[k] = !h.days[k];
                    }
                }
            }
            FwdHit::Target(k) => {
                let id = self.draft.channels.get(k).map(|c| c.id.clone());
                if let (Editing::Rule { draft, .. }, Some(id)) = (&mut self.editing, id) {
                    if let Some(i) = draft.then.forward.iter().position(|x| *x == id) {
                        draft.then.forward.remove(i);
                    } else {
                        draft.then.forward.push(id);
                    }
                }
            }
            FwdHit::Toast | FwdHit::MarkRead | FwdHit::Archive | FwdHit::Stop => {
                if let Editing::Rule { draft, .. } = &mut self.editing {
                    let a = &mut draft.then;
                    let flag = match hit {
                        FwdHit::Toast => &mut a.toast,
                        FwdHit::MarkRead => &mut a.mark_read,
                        FwdHit::Archive => &mut a.archive,
                        _ => &mut a.stop,
                    };
                    *flag = !*flag;
                }
            }
        }
    }

    // ------------------------------------------------------------------ paint

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        out: &mut Frame,
        panel: Rect,
        dpi: u32,
        t: &Theme,
        measure: &dyn Measure,
        hover: Option<FwdHit>,
        pressed: Option<FwdHit>,
    ) {
        // The page gets shorter while a message goes.
        self.scroll = self.scroll.clamp(0, self.max_scroll(panel, dpi, measure));
        let mut f = Frame::default();
        let color = |tone: Tone| -> Rgb {
            match tone {
                Tone::Primary => t.text_primary,
                Tone::Secondary => t.text_secondary,
                Tone::Muted => t.text_muted,
                Tone::Ok => t.status_ok,
                Tone::Err => t.status_err,
                Tone::Caution => t.caution_text,
            }
        };
        let state = |h: FwdHit, possible: bool| {
            if !possible {
                Interaction::Disabled
            } else if pressed == Some(h) {
                Interaction::Pressed
            } else if hover == Some(h) {
                Interaction::Hover
            } else {
                Interaction::Normal
            }
        };
        let (els, _) = self.build(panel, dpi, measure);
        self.paint_els(&mut f, els, &state, &color, hover, t, dpi, measure);
        f.translate(0, -self.scroll);
        out.append_clipped(f, Self::viewport(panel, dpi));
        let active = self.grab.is_some() || hover == Some(FwdHit::Scrollbar);
        self.bar(panel, dpi, measure).paint(out, self.scroll, active, t, dpi);
        // The channel editor: the page behind is darkened and takes no clicks.
        if let Some(d) = self.dialog(panel, dpi, measure) {
            let from = out.ops.len();
            widgets::scrim(out, panel, t);
            out.overlay = Some((from, out.ops.len()));
            let mut f = Frame::default();
            self.paint_els(&mut f, d, &state, &color, hover, t, dpi, measure);
            out.append_clipped(f, panel);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_els(
        &mut self,
        f: &mut Frame,
        els: Vec<El>,
        state: &dyn Fn(FwdHit, bool) -> Interaction,
        color: &dyn Fn(Tone) -> Rgb,
        hover: Option<FwdHit>,
        t: &Theme,
        dpi: u32,
        measure: &dyn Measure,
    ) {
        let s = |v| scale(v, dpi);
        let now = self.now();
        let mut inputs = Vec::new();
        let mut menus = Vec::new();
        // The page while a message line is drawn apart: (page, what is seen, opacity).
        let mut page: Option<(Frame, Rect, f32)> = None;
        for e in els {
            match e {
                El::Reveal(clip, alpha) => page = Some((std::mem::take(f), clip, alpha)),
                El::RevealEnd => {
                    if let Some((outer, clip, alpha)) = page.take() {
                        let mut line = std::mem::replace(f, outer);
                        line.fade(alpha);
                        f.append_clipped(line, clip);
                    }
                }
                El::Card(r) => widgets::card(f, r, t, dpi),
                El::Dialog(r) => widgets::dialog_box(f, r, t, dpi),
                El::Text(r, text, font, tone) => f.text(r, text, font, color(tone), Align::Left),
                El::Para(r, text, font, tone) => f.paragraph(r, text, font, color(tone)),
                El::Label(r, text) => f.text(
                    Rect::new(r.x, r.y - s(20), r.w, s(18)),
                    text,
                    Font::Caption,
                    t.text_secondary,
                    Align::Left,
                ),
                El::Button(r, h, label, selected, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_fade(h, st, now);
                    widgets::button_with(f, r, &label, selected, st, amt, t, dpi)
                }
                El::Subtle(r, h, label, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_fade(h, st, now);
                    widgets::subtle_button_with(f, r, &label, st, amt, t, dpi)
                }
                El::Flat(r, h, label, icon, font, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_fade(h, st, now);
                    widgets::flat_button_with(f, r, icon, &label, font, st, amt, t, dpi)
                }
                El::Icon(r, h, glyph, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_fade(h, st, now);
                    widgets::icon_button_with(f, r, glyph, st, amt, t, dpi)
                }
                El::Segments(outer, segs) => self.paint_segments(f, outer, &segs, state, now, t, dpi),
                El::Trigger(r, h, label, open) => {
                    let p = self
                        .chevrons
                        .progress(&format!("{h:?}"), open, std::time::Instant::now());
                    nlm_fluent::flyout::combo(f, r, &label, state(h, true), open, p, t, dpi)
                }
                El::Menu(fl, acts) => menus.push((fl, acts)),
                El::Toggle(r, h, on, enabled) => {
                    // The knob on a standard spring, the hover fading (Tor ui-design §6.1).
                    let key = format!("{h:?}");
                    let progress = self.toggles.progress(&key, on, now);
                    let amt = self.hovers.amount(&key, enabled && hover == Some(h), now);
                    widgets::toggle_with(f, r, progress, amt, !enabled, t, dpi)
                }
                El::Input(r, field, placeholder) => inputs.push((r, field, placeholder)),
            }
        }
        for (r, field, placeholder) in inputs {
            let focused = self.focus == Some(field);
            let enabled = self.input_enabled(field);
            let hovered =
                hover == Some(FwdHit::Input(field)) || (field == Field::Secret && hover == Some(FwdHit::Reveal));
            let placeholder = if field == Field::Secret && self.editing_secret_stored() {
                tr(self.lang, "（不變更）", "(unchanged)")
            } else {
                placeholder
            };
            if let Some(ti) = self.inputs.get_mut(&field) {
                ti.paint(f, r, focused, hovered, false, placeholder, t, dpi, measure);
            }
            if !enabled {
                f.round_rect(r, s(4) as f32, t.card_bg, 0.55, None);
            }
        }
        // Drop-downs last, above the boxes.
        for (mut fl, acts) in menus {
            fl.hover = hover.and_then(|h| acts.iter().position(|a| *a == h));
            fl.paint(f, t, dpi, std::time::Instant::now() + std::time::Duration::from_secs(1));
        }
    }

    /// A control's hover amount, fading over 0.12 s (Tor ui-design §5.2).
    fn hover_fade(&mut self, h: FwdHit, st: Interaction, now: std::time::Instant) -> f32 {
        let on = matches!(st, Interaction::Hover | Interaction::Pressed);
        self.hovers.amount(&format!("{h:?}"), on, now)
    }

    /// A pill segmented control (Tor ui-design §6.2): the accent pill's left and right edges
    /// each follow a standard spring, kept inside the outer shape; a segment's text turns
    /// white as the pill covers it; unselected segments fade in a hover fill.
    #[allow(clippy::too_many_arguments)]
    fn paint_segments(
        &mut self,
        f: &mut Frame,
        outer: Rect,
        segs: &[(Rect, FwdHit, String, bool)],
        state: &dyn Fn(FwdHit, bool) -> Interaction,
        now: std::time::Instant,
        t: &Theme,
        dpi: u32,
    ) {
        let s = |v| scale(v, dpi);
        f.round_rect(outer, s(7) as f32, t.btn_bg, 1.0, None);
        let (lo, hi) = ((outer.x + s(2)) as f32, (outer.right() - s(2)) as f32);
        let mut pill = None;
        if let (Some(sel), Some(first)) = (segs.iter().find(|g| g.3), segs.first()) {
            let key = format!("segments {:?}", first.1);
            let l = self
                .springs
                .follow(&format!("{key} l"), sel.0.x as f32, now)
                .clamp(lo, hi);
            let r = self
                .springs
                .follow(&format!("{key} r"), sel.0.right() as f32, now)
                .clamp(lo, hi)
                .max(l + 1.0);
            pill = Some((l, r));
            f.round_rect(
                Rect::new(l.round() as i32, sel.0.y, (r - l).round() as i32, sel.0.h),
                s(m::RADIUS_BUTTON) as f32,
                t.accent.base,
                1.0,
                None,
            );
        }
        for (r, h, label, selected) in segs {
            let st = state(*h, true);
            let hot = self.hovers.amount(
                &format!("{h:?}"),
                !*selected && matches!(st, Interaction::Hover | Interaction::Pressed),
                now,
            );
            if hot > 0.0 {
                f.round_rect(*r, s(m::RADIUS_BUTTON) as f32, t.btn_hover_bg, hot, None);
            }
            let covered = pill.map_or(0.0, |(l, rr): (f32, f32)| {
                let overlap = (rr.min(r.right() as f32) - l.max(r.x as f32)).max(0.0);
                (overlap / r.w.max(1) as f32).clamp(0.0, 1.0)
            });
            let fg = nlm_fluent::color::lerp(t.text_primary, t.accent.on_accent(), covered);
            f.text(*r, label.clone(), Font::Body, fg, Align::Center);
            if st == Interaction::Pressed {
                widgets::press_overlay(f, *r, t, dpi);
            }
        }
    }

    fn editing_secret_stored(&self) -> bool {
        match &self.editing {
            Editing::Channel { draft, .. } => self.secret_stored(&draft.id),
            _ => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bridge::Asked;
    use nlm_core::forward::ForwardStatus;
    use nlm_fluent::frame::ApproxMeasure;

    fn page() -> ForwardPage {
        let mut p = ForwardPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Forward(Box::new(ForwardView {
            config: ForwardConfig::default(),
            status: ForwardStatus::default(),
            receivers: Default::default(),
        })));
        p
    }

    /// Where the control `h` is drawn.
    fn find(els: &[El], h: FwdHit) -> Option<Rect> {
        els.iter().find_map(|e| match e {
            El::Button(r, x, ..) | El::Subtle(r, x, ..) | El::Flat(r, x, ..) | El::Icon(r, x, ..) if *x == h => {
                Some(*r)
            }
            El::Segments(_, segs) => segs.iter().find(|g| g.1 == h).map(|g| g.0),
            _ => None,
        })
    }

    fn channel(enabled: bool) -> Channel {
        Channel {
            id: "c1".into(),
            name: "ntfy".into(),
            enabled,
            kind: ChannelKind::Ntfy {
                server: "https://ntfy.sh".into(),
                topic: "t".into(),
            },
        }
    }

    /// The forward page against Tor ui-design §6.1–6.5: "+ 新增通道 / 新增規則" are flat
    /// buttons with an icon in the action row (14.5 px); a card's actions are row-end flat
    /// buttons on the switch's centre line, the switch 30 px from the right; the channel type
    /// and the encryption are pill segmented controls; the help links are flat buttons;
    /// Done is the primary button left of Cancel, both at least 120 wide.
    #[test]
    fn controls_follow_the_design_manual() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 860);
        let mut p = page();
        p.draft.channels.push(channel(true));
        let rule = |id: &str| Rule {
            id: id.into(),
            name: id.into(),
            enabled: true,
            when: Match::default(),
            then: Actions::default(),
        };
        p.draft.rules.push(rule("a"));
        p.draft.rules.push(rule("b"));
        let (els, _) = p.build(panel, 96, &m);
        for h in [FwdHit::AddChannel, FwdHit::AddRule] {
            assert!(
                els.iter().any(|e| matches!(e,
                    El::Flat(r, x, _, Some(widgets::GLYPH_ADD), Font::Action, true) if *x == h && r.h == 28)),
                "{h:?}"
            );
        }
        assert!(!els
            .iter()
            .any(|e| matches!(e, El::Button(_, FwdHit::AddChannel | FwdHit::AddRule, ..))));
        let toggle = els
            .iter()
            .find_map(|e| match e {
                El::Toggle(r, FwdHit::ChannelToggle(0), ..) => Some(*r),
                _ => None,
            })
            .unwrap();
        let card = els
            .iter()
            .filter_map(|e| match e {
                El::Card(r) if r.contains(toggle.x, toggle.y) => Some(*r),
                _ => None,
            })
            .next_back()
            .unwrap();
        assert_eq!(card.right() - toggle.right(), 30);
        for h in [FwdHit::ChannelTest(0), FwdHit::ChannelEdit(0), FwdHit::ChannelDelete(0)] {
            let r = find(&els, h).unwrap();
            assert!(els.iter().any(|e| matches!(e, El::Subtle(_, x, ..) if *x == h)));
            assert_eq!(
                (r.h, r.y + r.h / 2),
                (28, toggle.y + toggle.h / 2),
                "{h:?} on the switch's line"
            );
        }
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Icon(_, FwdHit::RuleDown(0), _, true))));
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Icon(_, FwdHit::RuleUp(0), _, false))));
        // The channel editor.
        p.click(FwdHit::AddChannel);
        p.click(FwdHit::Kind(0));
        let d = p.dialog(panel, 96, &m).unwrap();
        let segs: Vec<_> = d
            .iter()
            .filter_map(|e| match e {
                El::Segments(o, g) => Some((*o, g.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(segs.len(), 2, "type and encryption");
        assert_eq!(segs[0].1.len(), 6);
        assert_eq!(segs[0].0.h, 28);
        assert!(segs[0].1.iter().all(|g| g.0.h == 24));
        assert!(segs[0].1[0].3, "e-mail selected");
        for h in [FwdHit::GmailPreset, FwdHit::Link(0), FwdHit::Link(1)] {
            assert!(d
                .iter()
                .any(|e| matches!(e, El::Flat(r, x, _, None, Font::Body, true) if *x == h && r.h == 28)));
        }
        let done = d.iter().find_map(|e| match e {
            El::Button(r, FwdHit::Done, _, true, true) => Some(*r),
            _ => None,
        });
        let cancel = d.iter().find_map(|e| match e {
            El::Button(r, FwdHit::Cancel, _, false, true) => Some(*r),
            _ => None,
        });
        let (done, cancel) = (done.expect("Done is primary"), cancel.unwrap());
        assert!(done.x < cancel.x && done.w == cancel.w && done.w >= 120 && done.h == 30);
    }

    /// Tor ui-design §6.1: a forward-page switch moves on a standard spring (no jump), the
    /// first sight settled; §6.2: the type pill slides with its two edges on springs.
    #[test]
    fn switches_and_pill_animate() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 860);
        let t = Theme::new(true, nlm_fluent::theme::Accent::default());
        let t0 = std::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut p = page();
        p.draft.channels.push(channel(false));
        let knob = |p: &mut ForwardPage, at| {
            p.clock = Some(at);
            let mut f = Frame::default();
            p.paint(&mut f, panel, 96, &t, &m, None, None);
            f.ops
                .iter()
                .find_map(|o| match o {
                    nlm_fluent::frame::Op::Circle { cx, .. } => Some(*cx),
                    _ => None,
                })
                .unwrap()
        };
        let off = knob(&mut p, t0);
        assert!(!p.animating(t0), "first sight is settled");
        p.click(FwdHit::ChannelToggle(0));
        assert!(p.draft.channels[0].enabled);
        let _ = knob(&mut p, t0);
        let mid = knob(&mut p, ms(40));
        assert!(p.animating(ms(40)));
        let end = knob(&mut p, ms(2000));
        assert!(mid > off && mid < end, "{off} {mid} {end}");
        assert!((end - off - 20.0).abs() < 0.01, "knob moves 20 px");
        // The pill.
        p.click(FwdHit::AddChannel);
        p.click(FwdHit::Kind(0));
        let pill = |p: &mut ForwardPage, at| {
            p.clock = Some(at);
            let mut f = Frame::default();
            p.paint(&mut f, panel, 96, &t, &m, None, None);
            f.ops
                .iter()
                .find_map(|o| match o {
                    nlm_fluent::frame::Op::RoundRect { rect, fill, .. } if *fill == t.accent.base && rect.h == 24 => {
                        Some(*rect)
                    }
                    _ => None,
                })
                .unwrap()
        };
        let a = pill(&mut p, ms(3000));
        p.click(FwdHit::Kind(3));
        let _ = pill(&mut p, ms(3000));
        let b = pill(&mut p, ms(3050));
        let c = pill(&mut p, ms(6000));
        assert!(b.x > a.x && b.x < c.x, "{a:?} {b:?} {c:?}");
        let d = p.dialog(panel, 96, &m).unwrap();
        let target = find(&d, FwdHit::Kind(3)).unwrap();
        assert_eq!((c.x, c.w), (target.x, target.w));
    }

    fn type_into(p: &mut ForwardPage, f: Field, text: &str) {
        p.focus = Some(f);
        let t = p.inputs.get_mut(&f).unwrap();
        t.set_text("");
        for c in text.chars() {
            t.key(&Key::Char(c));
        }
        p.blur();
    }

    #[test]
    fn channel_and_rule_editing() {
        let mut p = page();
        p.click(FwdHit::AddChannel);
        p.click(FwdHit::Kind(1)); // Telegram
        type_into(&mut p, Field::Name, "我的 Telegram");
        p.click(FwdHit::Done);
        assert_eq!(p.error.as_deref(), Some("chat id must be a number or @channel"));
        type_into(&mut p, Field::ChatId, "123456");
        p.click(FwdHit::Done);
        assert_eq!(p.error.as_deref(), Some("請輸入 Bot token"));
        type_into(&mut p, Field::Secret, "1:abc");
        p.click(FwdHit::Done);
        assert_eq!(p.error, None);
        assert_eq!(p.draft.channels.len(), 1);
        let id = p.draft.channels[0].id.clone();
        assert_eq!(p.secrets.get(&id), Some(&Some("1:abc".into())));
        assert!(
            p.dirty() && p.testable(0),
            "unsaved channels can be tested (the draft is sent)"
        );

        // A rule forwarding errors at night to it.
        p.click(FwdHit::AddRule);
        type_into(&mut p, Field::Name, "夜間錯誤");
        p.click(FwdHit::Level(Severity::Error));
        p.click(FwdHit::Source(0));
        type_into(&mut p, Field::Keywords, "RAID, 硬碟、溫度");
        p.click(FwdHit::Hours);
        type_into(&mut p, Field::HoursFrom, "25:00");
        p.click(FwdHit::Done);
        assert_eq!(p.error.as_deref(), Some("時段格式為 HH:MM"));
        type_into(&mut p, Field::HoursFrom, "22:30");
        p.click(FwdHit::Toast);
        p.click(FwdHit::Done);
        assert_eq!(p.error, None);
        let r = &p.draft.rules[0];
        assert_eq!(
            r.then.forward,
            std::slice::from_ref(&id),
            "the first channel is preselected"
        );
        assert_eq!(r.when.keywords, ["RAID", "硬碟", "溫度"]);
        assert_eq!(r.when.hours.map(|h| (h.from, h.to)), Some((1350, 420)));
        assert!(!r.then.toast && r.when.sources == [Source::Smtp]);
        assert!(p.rule_line(r).contains("我的 Telegram"));
        assert!(p.draft.issues().is_empty(), "{:?}", p.draft.issues());

        // Apply sends the draft and the secret.
        p.click(FwdHit::Apply);
        match p.commands.last().cloned() {
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
                ConfigChange::Forward { forward, secrets } => {
                    assert_eq!(forward, p.draft);
                    assert_eq!(secrets, vec![(id.clone(), Some("1:abc".into()))]);
                }
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
        assert!(p.busy);
        p.apply(UiEvent::NetworkApplied(Origin::Forward, Ok(vec![])));
        assert!(!p.busy && p.secrets.is_empty());
        assert_eq!(p.commands.last(), Some(&UiCommand::LoadForward));
        // Saved: now it can be tested.
        let saved = p.draft.clone();
        p.apply(UiEvent::Forward(Box::new(ForwardView {
            config: saved,
            status: ForwardStatus {
                channels: vec![ChannelStatus {
                    id: id.clone(),
                    secret_set: true,
                    ..Default::default()
                }],
            },
            receivers: Default::default(),
        })));
        assert!(p.testable(0));
        p.click(FwdHit::ChannelTest(0));
        assert!(matches!(p.commands.last(), Some(UiCommand::TestChannel(c, None)) if c.id == id));
        p.apply(UiEvent::ChannelTested(id.clone(), Err("HTTP 401".into())));
        assert!(p.channel_line(0, &p.draft.channels[0].clone()).0.contains("HTTP 401"));
        // Deleting the channel removes it from rules and clears its secret.
        p.click(FwdHit::ChannelDelete(0));
        assert!(p.draft.rules[0].then.forward.is_empty());
        assert_eq!(p.secrets.get(&id), Some(&None));
        p.click(FwdHit::Revert);
        assert!(!p.dirty());
    }

    /// A channel can be tested from its editor before "done" and "apply", with the typed secret.
    #[test]
    fn editor_sends_a_test_of_the_draft() {
        let mut p = page();
        p.click(FwdHit::AddChannel);
        p.click(FwdHit::Kind(1));
        type_into(&mut p, Field::Name, "tg");
        type_into(&mut p, Field::ChatId, "12345");
        p.click(FwdHit::EditorTest);
        assert!(p.error.is_some(), "the token is missing");
        type_into(&mut p, Field::Secret, "1:abc");
        p.error = None;
        p.click(FwdHit::EditorTest);
        assert!(p.error.is_none());
        match p.commands.last() {
            Some(UiCommand::TestChannel(c, Some(s))) => {
                assert_eq!(s, "1:abc");
                assert!(matches!(c.kind, ChannelKind::Telegram { .. }));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Adding and editing a channel happen in a dialog above the darkened page, which takes
    /// no clicks meanwhile; Gmail can be filled in with one click.
    #[test]
    fn channels_are_edited_in_a_dialog() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 860);
        let mut p = page();
        p.click(FwdHit::AddChannel);
        p.click(FwdHit::Kind(0)); // e-mail
        let d = p.dialog(panel, 96, &m).expect("a dialog");
        let button = |els: &[El], h: FwdHit| find(els, h);
        let bx = match d.first() {
            Some(El::Dialog(r)) => *r,
            _ => panic!("the box comes first"),
        };
        assert!(bx.bottom() <= panel.bottom(), "fits: {bx:?}");
        for h in [FwdHit::Done, FwdHit::GmailPreset, FwdHit::Link(0), FwdHit::Kind(5)] {
            let r = button(&d, h).unwrap();
            assert!(
                bx.contains(r.x, r.y) && bx.contains(r.right() - 1, r.bottom() - 1),
                "{h:?} {r:?}"
            );
            // Clicked where it is drawn, whatever the page's scroll.
            assert_eq!(p.hit(r.x + 3, r.y + 3, panel, 96, &m), Some(h));
        }
        // The page behind: the "add channel" button there does nothing now.
        let (els, _) = p.build(panel, 96, &m);
        let add = button(&els, FwdHit::AddChannel).unwrap();
        assert_eq!(p.hit(add.x + 3, add.y + 3, panel, 96, &m), Some(FwdHit::Area));
        type_into(&mut p, Field::User, "me@gmail.com");
        p.click(FwdHit::GmailPreset);
        assert_eq!(p.input(Field::Host), "smtp.gmail.com");
        assert_eq!(p.input(Field::Port), "587");
        assert_eq!(p.input(Field::From), "me@gmail.com");
        p.click(FwdHit::Link(0));
        assert!(p
            .commands
            .iter()
            .any(|c| matches!(c, UiCommand::OpenUrl(u) if u.contains("apppasswords"))));
        type_into(&mut p, Field::Name, "Gmail");
        type_into(&mut p, Field::To, "me@gmail.com");
        type_into(&mut p, Field::Secret, "abcd efgh ijkl mnop");
        p.click(FwdHit::Done);
        assert_eq!(p.error, None);
        assert!(p.dialog(panel, 96, &m).is_none());
        // Its card: borderless actions; editing opens the dialog again; Esc closes it.
        let (els, _) = p.build(panel, 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Subtle(_, FwdHit::ChannelEdit(0), ..))));
        p.click(FwdHit::ChannelEdit(0));
        assert!(p.dialog(panel, 96, &m).is_some());
        p.key(&Key::Escape);
        assert!(p.dialog(panel, 96, &m).is_none());
    }

    /// The rule's severity is a drop-down; choosing closes it, a click outside only closes it.
    #[test]
    fn rule_severity_drop_down() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 860);
        let mut p = page();
        p.click(FwdHit::AddRule);
        let d = p.dialog(panel, 96, &m).unwrap();
        let trig = d
            .iter()
            .find_map(|e| match e {
                El::Trigger(r, FwdHit::LevelMenu, ..) => Some(*r),
                _ => None,
            })
            .unwrap();
        assert_eq!(p.hit(trig.x + 4, trig.y + 4, panel, 96, &m), Some(FwdHit::LevelMenu));
        p.click(FwdHit::LevelMenu);
        let d = p.dialog(panel, 96, &m).unwrap();
        let fl = d
            .iter()
            .find_map(|e| match e {
                El::Menu(fl, _) => Some(fl.rect()),
                _ => None,
            })
            .expect("the open menu");
        // Outside the menu: closes it only.
        assert_eq!(p.hit(fl.right() + 30, fl.y + 5, panel, 96, &m), Some(FwdHit::LevelMenu));
        // The 4th item (警告).
        let h = p.hit(fl.x + 10, fl.y + scale(4, 96) + 3 * scale(36, 96) + 10, panel, 96, &m);
        let Some(FwdHit::Level(lv)) = h else { panic!("{h:?}") };
        p.click(FwdHit::Level(lv));
        assert!(!p.level_menu);
        match &p.editing {
            Editing::Rule { draft, .. } => assert_eq!(draft.when.min_severity, lv),
            _ => panic!(),
        }
        // The schedule card opens its time and days with its switch.
        let count = |p: &ForwardPage| {
            p.dialog(panel, 96, &m)
                .unwrap()
                .iter()
                .filter(|e| matches!(e, El::Button(_, FwdHit::Day(_), ..)))
                .count()
        };
        assert_eq!(count(&p), 0);
        p.click(FwdHit::Hours);
        assert_eq!(count(&p), 7);
    }

    #[test]
    fn layout_hits_and_paint() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = page();
        for k in 0..KINDS.len() {
            p.click(FwdHit::AddChannel);
            p.click(FwdHit::Kind(k));
            let els = p.dialog(panel, 96, &m).expect("the channel dialog");
            // Every box can be hit where it is drawn.
            for e in &els {
                if let El::Input(r, f, _) = e {
                    let hit = p.hit(r.x + 4, r.y + r.h / 2, panel, 96, &m);
                    assert_eq!(hit, Some(FwdHit::Input(*f)), "{k} {f:?}");
                }
            }
            let t = Theme::new(true, nlm_fluent::theme::Accent::default());
            let mut f = Frame::default();
            p.paint(&mut f, panel, 96, &t, &m, None, None);
            p.click(FwdHit::Cancel);
        }
        p.click(FwdHit::AddRule);
        let t = Theme::new(false, nlm_fluent::theme::Accent::default());
        let mut f = Frame::default();
        p.paint(&mut f, panel, 96, &t, &m, None, None);
        // Rules are edited in a dialog too.
        let els = p.dialog(panel, 96, &m).expect("the rule dialog");
        for e in &els {
            if let El::Input(r, f, _) = e {
                if p.input_enabled(*f) {
                    assert_eq!(
                        p.hit(r.x + 4, r.y + r.h / 2, panel, 96, &m),
                        Some(FwdHit::Input(*f)),
                        "{f:?}"
                    );
                }
            }
        }
        let done = els
            .iter()
            .find_map(|e| match e {
                El::Button(r, FwdHit::Done, ..) => Some(*r),
                _ => None,
            })
            .unwrap();
        assert_eq!(p.hit(done.x + 5, done.y + 5, panel, 96, &m), Some(FwdHit::Done));
        p.key(&Key::Escape);
        assert!(p.dialog(panel, 96, &m).is_none(), "Esc closes it");
        p.click(FwdHit::AddRule);
        p.click(FwdHit::Cancel);
        let mut f = Frame::default();
        p.paint(&mut f, panel, 96, &t, &m, None, None);
    }

    /// The settings read and a save under way.
    /// Whether `p` is waiting for the answer to a save (for the control center's tests).
    pub(crate) fn is_saving(p: &ForwardPage) -> bool {
        p.busy
    }

    pub(crate) fn saving() -> ForwardPage {
        let mut p = page();
        p.draft.channels.push(channel(true));
        p.click(FwdHit::Apply);
        assert!(p.busy);
        p
    }

    /// S10: another page's answer to its save is not this page's.
    #[test]
    fn another_pages_answer_is_not_this_pages() {
        let mut p = saving();
        for other in Origin::ALL.into_iter().filter(|o| *o != Origin::Forward) {
            p.apply(UiEvent::NetworkApplied(other, Err("another page".into())));
        }
        assert!(p.busy && p.result.is_none());
        p.apply(UiEvent::NetworkApplied(Origin::Forward, Err("已取消".into())));
        assert!(!p.busy);
        assert_eq!(p.result, Some(Err("已取消".into())));
    }

    /// I5: every save ends with its own answer, so an error arriving meanwhile is another
    /// request's: the page goes on applying and then shows what its save answered.
    #[test]
    fn an_error_is_not_the_answer_to_a_save() {
        let mut p = saving();
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.busy && p.result.is_none());
        p.apply(UiEvent::NetworkApplied(Origin::Forward, Err("已取消".into())));
        assert!(!p.busy);
        assert_eq!(p.result, Some(Err("已取消".into())));
    }

    /// A channel test is answered by its own event, a failure included: an error of another
    /// request does not end the wait, the answer does and its reason is shown.
    #[test]
    fn a_channel_test_ends_with_its_own_answer() {
        let mut p = page();
        p.draft.channels.push(channel(true));
        p.click(FwdHit::ChannelTest(0));
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert_eq!(p.tests.get("c1"), Some(&TestState::Busy));
        let line = p.channel_line(0, &channel(true)).0;
        assert!(line.contains("測試中…") && !line.contains("pipe"), "{line}");
        p.apply(UiEvent::ChannelTested("c1".into(), Err("HTTP 401".into())));
        assert!(p.channel_line(0, &channel(true)).0.contains("測試失敗：HTTP 401"));
    }

    fn texts(els: &[El]) -> Vec<String> {
        els.iter()
            .filter_map(|e| match e {
                El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    /// The enabled state of what changes the draft or saves it.
    fn editing_controls(els: &[El]) -> Vec<(FwdHit, bool)> {
        els.iter()
            .filter_map(|e| match e {
                El::Toggle(_, h, _, on)
                | El::Subtle(_, h, _, on)
                | El::Flat(_, h, _, _, _, on)
                | El::Icon(_, h, _, on)
                | El::Button(_, h, _, _, on) => Some((*h, *on)),
                _ => None,
            })
            .filter(|(h, _)| {
                !matches!(
                    h,
                    FwdHit::Reload | FwdHit::ChannelTest(_) | FwdHit::RetryFailed | FwdHit::Revert
                )
            })
            .collect()
    }

    /// A failed read is said so with "read again"; the draft cannot be changed or applied
    /// until a read succeeds, and "no channels yet" is not claimed of what was not read.
    #[test]
    fn a_failed_read_is_shown_and_can_be_retried() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 900);
        let retry = |els: &[El]| {
            els.iter().find_map(|e| match e {
                El::Subtle(r, FwdHit::Reload, label, on) => Some((*r, label.clone(), *on)),
                _ => None,
            })
        };
        let loads = |p: &ForwardPage| p.commands.iter().filter(|c| **c == UiCommand::LoadForward).count();
        let saves = |p: &ForwardPage| p.commands.iter().any(|c| matches!(c, UiCommand::ApplyConfig(..)));
        let view = || {
            UiEvent::Forward(Box::new(ForwardView {
                config: ForwardConfig {
                    channels: vec![channel(true)],
                    ..Default::default()
                },
                status: ForwardStatus::default(),
                receivers: Default::default(),
            }))
        };
        for (lang, want, button) in [
            (Lang::Zh, "無法讀取：pipe", "重新讀取"),
            (Lang::En, "Cannot read: pipe", "Read again"),
            (Lang::Ja, "読み取れません：pipe", "再読み込み"),
        ] {
            let mut p = ForwardPage::new(lang);
            p.connected = true;
            p.load();
            p.apply(UiEvent::Error(Asked::Forward, "pi\u{202E}pe".into()));
            let els = p.build(panel, 96, &m).0;
            assert_eq!(texts(&els), [want], "nothing but the message");
            assert_eq!(editing_controls(&els), []);
            let (r, label, on) = retry(&els).expect("a retry button");
            assert!((label.as_str(), on) == (button, true));
            assert_eq!(p.hit(r.x + 3, r.y + 3, panel, 96, &m), Some(FwdHit::Reload));
            p.click(FwdHit::Reload);
            p.click(FwdHit::Reload);
            assert_eq!(loads(&p), 2, "one read at a time");
            let els = p.build(panel, 96, &m).0;
            assert!(texts(&els) == [want] && !retry(&els).unwrap().2);
            p.apply(view());
            let els = p.build(panel, 96, &m).0;
            assert!(!texts(&els).iter().any(|t| t == want) && retry(&els).is_none());
            // Unapplied changes, then a read that fails: they stay but cannot be applied.
            p.click(FwdHit::ChannelToggle(0));
            let els = p.build(panel, 96, &m).0;
            assert!(
                editing_controls(&els).iter().all(|c| c.1),
                "{:?}",
                editing_controls(&els)
            );
            p.load();
            p.click(FwdHit::Apply);
            assert!(!saves(&p), "not from a copy being read again");
            p.apply(UiEvent::Error(Asked::Forward, "pipe".into()));
            let els = p.build(panel, 96, &m).0;
            assert!(texts(&els).iter().any(|t| t == want) && retry(&els).unwrap().2);
            let off = editing_controls(&els);
            assert!(off.len() >= 6 && off.iter().all(|c| !c.1), "{off:?}");
            p.click(FwdHit::Apply);
            assert!(!saves(&p) && p.dirty());
            p.click(FwdHit::Reload);
            p.apply(view());
            assert!(p.dirty(), "the draft is kept");
            p.click(FwdHit::Apply);
            assert!(saves(&p));
            p.connected = false;
            p.load();
            p.apply(UiEvent::Error(Asked::Forward, "pipe".into()));
            assert!(!retry(&p.build(panel, 96, &m).0).unwrap().2);
        }
    }

    /// A read that fails while a save is under way is noted, and the save goes on.
    #[test]
    fn a_failed_read_does_not_end_a_save() {
        let mut p = saving();
        p.load();
        p.apply(UiEvent::Error(Asked::Forward, "pipe".into()));
        assert!(p.busy && p.result.is_none());
        assert_eq!(p.reading.error(), Some("pipe"));
        p.apply(UiEvent::NetworkApplied(Origin::Forward, Err("no".into())));
        assert!(!p.busy && p.result == Some(Err("no".into())));
    }

    /// Another page's failed read is not shown here.
    #[test]
    fn only_its_own_failed_read_is_shown() {
        let mut p = page();
        p.load();
        for kind in Asked::ALL.into_iter().filter(|k| *k != Asked::Forward) {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert_eq!(p.reading.error(), None);
        p.apply(UiEvent::Error(Asked::Forward, "pipe".into()));
        assert_eq!(p.reading.error(), Some("pipe"));
    }

    pub(crate) fn shown(p: &ForwardPage) -> Vec<String> {
        let m = ApproxMeasure { dpi: 96 };
        texts(&p.build(Rect::new(195, 0, 945, 900), 96, &m).0)
    }

    /// Where everything but the message lines is, and the page's height; what follows a line
    /// must begin below what is seen of it.
    fn rest(p: &ForwardPage, panel: Rect, dpi: u32) -> Vec<i32> {
        let (els, height) = p.build(panel, dpi, &ApproxMeasure { dpi });
        let (mut out, mut line, mut floor) = (vec![height], None, i32::MIN);
        for e in &els {
            match e {
                El::Reveal(clip, _) => {
                    // The line above ends where this one is first seen.
                    assert!(out[1..].iter().all(|y| *y < clip.y) && clip.right() <= panel.right());
                    line = Some(*clip);
                }
                El::RevealEnd => floor = line.take().unwrap().bottom(),
                _ if line.is_some() => {}
                El::Card(r)
                | El::Text(r, ..)
                | El::Para(r, ..)
                | El::Button(r, ..)
                | El::Subtle(r, ..)
                | El::Flat(r, ..)
                | El::Icon(r, ..)
                | El::Toggle(r, ..) => {
                    assert!(r.y >= floor, "content at {} over a line down to {floor}", r.y);
                    out.push(r.y);
                }
                _ => {}
            }
        }
        out
    }

    /// The opacity of the text that contains `what`, if painted.
    fn painted(p: &mut ForwardPage, panel: Rect, dpi: u32, what: &str) -> Option<f32> {
        let t = Theme::new(true, nlm_fluent::theme::Accent::default());
        let mut f = Frame::default();
        p.paint(&mut f, panel, dpi, &t, &ApproxMeasure { dpi }, None, None);
        f.ops.iter().find_map(|o| match o {
            nlm_fluent::frame::Op::Text(x) if x.text.contains(what) => Some(x.alpha),
            _ => None,
        })
    }

    /// Both message lines slide in and out: the page moves with them and answers clicks
    /// where it is, the button only while the message lasts.
    #[test]
    fn messages_slide_in_and_out() {
        use std::time::{Duration, Instant};
        crate::form::ANIMATIONS.with(|a| a.set(true));
        let t0 = Instant::now();
        let view = || {
            UiEvent::Forward(Box::new(ForwardView {
                config: ForwardConfig {
                    channels: vec![channel(true)],
                    ..Default::default()
                },
                status: ForwardStatus::default(),
                receivers: Default::default(),
            }))
        };
        type Act = fn(&mut ForwardPage, UiEvent);
        let read: (Act, Act) = (
            |p, _| {
                p.load();
                p.apply(UiEvent::Error(Asked::Forward, "zzz ".repeat(75)));
            },
            |p, view| {
                p.load();
                p.apply(view);
            },
        );
        let operation: (Act, Act) = (
            |p, _| p.apply(UiEvent::Operated(Origin::Forward, Err("zzz ".repeat(75)))),
            |p, _| p.apply(UiEvent::Operated(Origin::Forward, Ok(()))),
        );
        for dpi in [96, 144, 192] {
            for ((fail, over), first) in [(read, false), (read, true), (operation, false)] {
                let m = ApproxMeasure { dpi };
                let panel = Rect::new(scale(195, dpi), 0, scale(945, dpi), scale(1600, dpi));
                let mut p = ForwardPage::new(Lang::Zh);
                p.connected = true;
                if !first {
                    p.apply(view());
                }
                let set = |p: &mut ForwardPage, ms: u64| p.clock = Some(t0 + Duration::from_millis(ms));
                // Every usable control is hit where it is laid out; returns the rows at which
                // "read again" is.
                let clicks = |p: &ForwardPage| -> usize {
                    let els = p.build(panel, dpi, &m).0;
                    let mut line = false;
                    for e in &els {
                        match e {
                            El::Reveal(..) => line = true,
                            El::RevealEnd => line = false,
                            El::Button(r, h, _, _, true)
                            | El::Subtle(r, h, _, true)
                            | El::Flat(r, h, _, _, _, true)
                            | El::Toggle(r, h, _, true)
                                if !line =>
                            {
                                let at = p.hit(r.x + r.w / 2, r.y + r.h / 2, panel, dpi, &m);
                                assert_eq!(at, Some(*h));
                            }
                            _ => {}
                        }
                    }
                    let Some(b) = find(&els, FwdHit::Reload) else { return 0 };
                    (b.y - b.h..b.bottom() + b.h)
                        .filter(|y| p.hit(b.x + b.w / 2, *y, panel, dpi, &m) == Some(FwdHit::Reload))
                        .count()
                };
                let run = |p: &mut ForwardPage, from: u64| -> Vec<Vec<i32>> {
                    (0..=22)
                        .map(|i| {
                            set(p, from + i * 10);
                            clicks(p);
                            rest(p, panel, dpi)
                        })
                        .collect()
                };
                let one_way = |steps: &[Vec<i32>]| {
                    let (a, b) = (&steps[0], &steps[22]);
                    assert_ne!(a, b, "it moves");
                    for w in steps.windows(2) {
                        for i in 0..a.len() {
                            let step = (w[1][i] - w[0][i]) * (b[i] - a[i]).signum();
                            let most = (b[i] - a[i]).abs() * 14 / 100 + 3;
                            assert!((0..=most).contains(&step), "{} → {}", w[0][i], w[1][i]);
                        }
                    }
                };
                set(&mut p, 0);
                let before = rest(&p, panel, dpi);
                fail(&mut p, view());
                if !first {
                    assert_eq!(rest(&p, panel, dpi), before, "no jump at the start");
                }
                assert_eq!((clicks(&p), painted(&mut p, panel, dpi, "zzz")), (0, Some(0.0)));
                one_way(&run(&mut p, 0));
                // On its way in, the button is clicked where it is seen and nowhere else.
                let mut partly = 0;
                for ms in (0..=220).step_by(20) {
                    set(&mut p, ms);
                    let els = p.build(panel, dpi, &m).0;
                    let Some(b) = find(&els, FwdHit::Reload) else { continue };
                    let clip = els.iter().find_map(|e| match e {
                        El::Reveal(c, _) => Some(*c),
                        _ => None,
                    });
                    let clip = clip.unwrap();
                    let seen = (b.y..b.bottom())
                        .filter(|y| (clip.y..clip.bottom()).contains(y))
                        .count();
                    assert_eq!(clicks(&p), seen, "at {ms}");
                    partly += usize::from(seen > 0 && (seen as i32) < b.h);
                }
                assert_eq!(partly > 0, find(&p.build(panel, dpi, &m).0, FwdHit::Reload).is_some());
                set(&mut p, 80);
                let a = painted(&mut p, panel, dpi, "zzz").unwrap();
                assert!(a > 0.0 && a < 1.0 && p.animating(p.now()), "{a}");
                set(&mut p, 1000);
                assert_eq!(painted(&mut p, panel, dpi, "zzz"), Some(1.0));
                assert!(!p.animating(p.now()));
                let there = rest(&p, panel, dpi);
                // Failed again: no replay.
                fail(&mut p, view());
                assert!(!p.animating(p.now()) && rest(&p, panel, dpi) == there);

                set(&mut p, 2000);
                over(&mut p, view());
                assert!(p.animating(p.now()));
                let steps = run(&mut p, 2000);
                one_way(&steps);
                if !first {
                    assert_eq!((&steps[0], &steps[22]), (&there, &before));
                }
                for ms in (2000..=2220).step_by(20) {
                    set(&mut p, ms);
                    assert_eq!(clicks(&p), 0, "at {ms}");
                }
                // Turned around half way: on from there.
                set(&mut p, 2110);
                let half = rest(&p, panel, dpi)[0];
                fail(&mut p, view());
                assert_eq!(rest(&p, panel, dpi)[0], half);
                over(&mut p, view());
                assert_eq!(rest(&p, panel, dpi)[0], half);
                set(&mut p, 2330);
                assert_eq!(painted(&mut p, panel, dpi, "zzz"), None);
                assert!(!p.animating(p.now()), "nothing left to paint");

                // It failed while the page was not shown: there when the page opens.
                fail(&mut p, view());
                set(&mut p, 9000);
                assert_eq!(painted(&mut p, panel, dpi, "zzz"), Some(1.0));
                assert!(!p.animating(p.now()));

                // Without the system's animations: gone and there at once.
                crate::form::ANIMATIONS.with(|a| a.set(false));
                over(&mut p, view());
                assert_eq!(painted(&mut p, panel, dpi, "zzz"), None);
                fail(&mut p, view());
                assert_eq!(painted(&mut p, panel, dpi, "zzz"), Some(1.0));
                assert!(!p.animating(p.now()));
                crate::form::ANIMATIONS.with(|a| a.set(true));
            }
        }
    }

    /// Scrolled to its end, the page stays there while a message goes and takes its height
    /// with it, instead of leaving an empty strip.
    #[test]
    fn a_page_scrolled_to_its_end_follows_a_message() {
        use std::time::{Duration, Instant};
        crate::form::ANIMATIONS.with(|a| a.set(true));
        let t0 = Instant::now();
        for dpi in [96, 144, 192] {
            let m = ApproxMeasure { dpi };
            let panel = Rect::new(scale(195, dpi), 0, scale(945, dpi), scale(300, dpi));
            let mut p = page();
            p.clock = Some(t0);
            p.apply(UiEvent::Operated(Origin::Forward, Err("zzz ".repeat(75))));
            p.clock = Some(t0 + Duration::from_millis(1000));
            let there = p.max_scroll(panel, dpi, &m);
            p.wheel(-120_000, panel, dpi, &m);
            assert_eq!(p.scroll, there);
            p.apply(UiEvent::Operated(Origin::Forward, Ok(())));
            for ms in (1000..=1220).step_by(20) {
                p.clock = Some(t0 + Duration::from_millis(ms));
                painted(&mut p, panel, dpi, "zzz");
                assert_eq!(p.scroll, p.max_scroll(panel, dpi, &m), "at {ms}");
            }
            assert!(0 < p.scroll && p.scroll < there);
            // Not at its end: it stays where it is.
            p.scroll = 1;
            painted(&mut p, panel, dpi, "zzz");
            assert_eq!(p.scroll, 1);
        }
    }
}
