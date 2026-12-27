//! Notification center page: filters, list, detail pane and actions. Platform-neutral; the
//! data arrives through [`InboxPage::set_data`] and actions leave as [`UiCommand`]s.

use crate::bridge::UiCommand;
use crate::form::{message_row, operation_failed_text, reveal_alpha, MessageRow, Notice};
use crate::text::{source_label, tr, Lang};
use nlm_core::notification::{Folder, Notification, Query, Severity, Source};
use nlm_fluent::anim::TimedSpring;
use nlm_fluent::color::Rgb;
use nlm_fluent::flyout::{self, Flyout};
use nlm_fluent::frame::{Align, Font, Frame, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput::{self as ti, Edit, Key, KeyReply, TextInput};
use nlm_fluent::theme::Theme;
use nlm_fluent::widgets::{self, Interaction, ScrollBar};
use nlm_fluent::Rect;
use std::collections::HashMap;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Inbox,
    Unread,
    Archived,
}

const FILTERS: [Filter; 3] = [Filter::Inbox, Filter::Unread, Filter::Archived];

impl Filter {
    /// Segoe Fluent Icons: Mail, MailFill (unread), Library (archive).
    fn glyph(self) -> char {
        match self {
            Filter::Inbox => '\u{E715}',
            Filter::Unread => '\u{E8A8}',
            Filter::Archived => '\u{E8F1}',
        }
    }

    fn label(self, l: Lang) -> &'static str {
        match self {
            Filter::Inbox => tr(l, "收件匣", "Inbox"),
            Filter::Unread => tr(l, "未讀", "Unread"),
            Filter::Archived => tr(l, "封存", "Archived"),
        }
    }

    pub fn query(self) -> Query {
        let mut q = Query {
            limit: 300,
            // Unread first in the inbox (the archive keeps plain time order).
            unread_first: self != Filter::Archived,
            ..Default::default()
        };
        match self {
            Filter::Inbox => q.folder = Some(Folder::Inbox),
            Filter::Unread => {
                q.folder = Some(Folder::Inbox);
                q.unread_only = true;
            }
            Filter::Archived => q.folder = Some(Folder::Archived),
        }
        q
    }
}

/// Which senders to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFilter {
    All,
    Mail,
    Syslog,
    Snmp,
    Webhook,
    System,
}

const SOURCE_FILTERS: [SourceFilter; 6] = [
    SourceFilter::All,
    SourceFilter::Mail,
    SourceFilter::Syslog,
    SourceFilter::Snmp,
    SourceFilter::Webhook,
    SourceFilter::System,
];

impl SourceFilter {
    fn label(self, l: Lang) -> &'static str {
        match self {
            SourceFilter::All => tr(l, "全部來源", "All sources"),
            SourceFilter::Mail => tr(l, "郵件", "Mail"),
            SourceFilter::Syslog => "Syslog",
            SourceFilter::Snmp => "SNMP Trap",
            SourceFilter::Webhook => "Webhook",
            SourceFilter::System => tr(l, "系統", "System"),
        }
    }

    fn sources(self) -> Vec<Source> {
        match self {
            SourceFilter::All => vec![],
            SourceFilter::Mail => vec![Source::Smtp],
            SourceFilter::Syslog => vec![Source::Syslog],
            SourceFilter::Snmp => vec![Source::Snmp],
            SourceFilter::Webhook => vec![Source::Webhook],
            SourceFilter::System => vec![Source::System, Source::Nas, Source::Nut],
        }
    }
}

const LEVEL_FILTERS: [Option<Severity>; 4] = [
    None,
    Some(Severity::Notice),
    Some(Severity::Warning),
    Some(Severity::Error),
];

fn level_label(l: Lang, v: Option<Severity>) -> &'static str {
    match v {
        None => tr(l, "全部等級", "All levels"),
        Some(Severity::Notice) => tr(l, "注意以上", "Notice and up"),
        Some(Severity::Warning) => tr(l, "警告以上", "Warning and up"),
        _ => tr(l, "錯誤以上", "Error and up"),
    }
}

/// Which pop-up menu is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    Source,
    Level,
    /// "批次動作": read all, archive or delete what the filters show.
    Bulk,
    /// Confirmation of the bulk delete (opens in place of the Bulk menu).
    ConfirmDelete,
    /// The detail pane's actions that did not fit (the ⋯ button, Tor ui-design §6.5).
    More,
}

/// Items of the bulk menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bulk {
    ReadAll,
    Archive,
    Delete,
}

impl Bulk {
    /// The item's icon in the popup menu (Segoe Fluent Icons).
    fn glyph(self) -> char {
        match self {
            Bulk::ReadAll => '\u{E8C3}',
            Bulk::Archive => '\u{E7B8}',
            Bulk::Delete => '\u{E74D}',
        }
    }
}

/// The bulk menu button's icon (Segoe Fluent Icons "MultiSelect").
const GLYPH_BULK: char = '\u{E762}';
const GLYPH_CANCEL: char = '\u{E711}';
/// The ⋯ button (Segoe Fluent Icons "More").
const GLYPH_MORE: char = '\u{E712}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    ToggleRead,
    TogglePin,
    ToggleArchive,
    Delete,
}

const ACTIONS: [Action; 4] = [
    Action::ToggleRead,
    Action::TogglePin,
    Action::ToggleArchive,
    Action::Delete,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxHit {
    Filter(Filter),
    /// Trigger buttons of the pop-up menus (§9.1).
    MenuButton(Menu),
    /// An item of the open menu.
    MenuItem(usize),
    Search,
    Scrollbar,
    Refresh,
    Row(i64),
    Action(Action),
    List,
}

/// Rectangles of one layout pass (UI coordinates).
struct Layout {
    filters: Vec<(Filter, Rect)>,
    search: Rect,
    source_btn: Rect,
    level_btn: Rect,
    read_all: Rect,
    refresh: Rect,
    list: Rect,
    detail: Rect,
    actions: Vec<(Action, Rect)>,
    /// The ⋯ button when some actions do not fit; they open in its popup menu.
    more: Option<Rect>,
    row_h: i32,
    /// Rows: the list inside its border and padding (scrollbar gutter excluded).
    rows: Rect,
    bar: ScrollBar,
    /// The line of a failure, as far as it has come.
    message: Option<Message>,
}

/// The line of a failure between the bar and the list.
struct Message {
    row: MessageRow,
    text: String,
    /// What is seen of it.
    clip: Rect,
    alpha: f32,
}

/// A change of the listed notifications, animating: rows in
/// both lists move from where they were shown to their new slot, new rows slide in from the
/// side `dir` and fade in, rows no longer listed slide out to the other side and fade out.
struct ListMotion {
    /// 0 → 1 on a critically damped spring (as the settings sub-page slide, Tor §5.2).
    spring: TimedSpring,
    /// The slot (row index) each row already listed was shown at when the change came.
    from: HashMap<i64, f32>,
    /// +1: new rows come from the right (and leaving ones go left); -1 the reverse.
    dir: i32,
    /// Rows no longer listed, with the slot they were shown at.
    leaving: Vec<(Notification, f32)>,
}

impl ListMotion {
    /// Where row `id` (now at `slot`) is drawn: (slot, horizontal offset in row widths,
    /// opacity).
    fn place(&self, id: i64, slot: usize, now: Instant) -> (f32, f32, f32) {
        let e = self.spring.value(now).clamp(0.0, 1.0);
        match self.from.get(&id) {
            Some(&was) => (was + (slot as f32 - was) * e, 0.0, 1.0),
            None => (slot as f32, self.dir as f32 * (1.0 - e), e),
        }
    }
}

/// Why a request failed, and whether it was for the list itself (then any list that arrives
/// later makes up for it) or for the whole of one notification (then that does).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Failed {
    why: String,
    list: bool,
    open: bool,
}

pub struct InboxPage {
    lang: Lang,
    filter: Filter,
    items: Vec<Notification>,
    loaded: bool,
    selected: Option<i64>,
    /// Opened here while unread (so read now): listed in their place, also under "Unread",
    /// until the list is refreshed or the folder or filters change.
    kept: Vec<Notification>,
    /// All of a notification whose body is cut in the list ([`Notification::body_cut`]), as
    /// [`UiCommand::Open`] brought it.
    whole: Option<Notification>,
    /// The notification last asked for in this way, while it stays selected.
    whole_asked: Option<i64>,
    /// It could not be had: the pane says that it shows only the beginning, instead of that
    /// the rest is loading.
    whole_failed: bool,
    /// The selected notification was cut in a list since it was opened: the line saying so
    /// keeps its room above the body, also once all of it is there, so the body stays put.
    cut_line: bool,
    scroll: i32,
    source: SourceFilter,
    level: Option<Severity>,
    search: TextInput,
    search_focus: bool,
    /// Where the search box is: in the title bar (Tor ui-design §6.7, §7.1), so above y = 0;
    /// set by the control center from the window size, `None` while there is no room.
    pub title_search: Option<Rect>,
    /// The menu buttons' morphing chevrons (Tor ui-design §5.4).
    chevrons: widgets::Chevrons,
    /// Hover fades of the menu button (Tor ui-design §5.2).
    hovers: widgets::Hovers,
    /// The actions behind the ⋯ button while its menu is open.
    overflow: Vec<Action>,
    menu: Option<(Menu, Flyout)>,
    /// The query whose list the open bulk menu was opened for, if that was known.
    bulk_opened: Option<Query>,
    /// The bulk delete was chosen: the control center opens its confirmation next.
    pub confirm_pending: bool,
    /// What the open confirmation deletes: the query whose list it was opened for.
    confirm: Option<Query>,
    /// Scrollbar drag: distance from the pointer to the thumb's top.
    grab: Option<i32>,
    /// Seconds east of UTC, for showing local times.
    utc_offset: i64,
    /// The list changing (new notifications, another folder or filter), see [`ListMotion`].
    motion: Option<ListMotion>,
    /// The side the next list comes from: set by a folder switch (by the folders' order).
    next_dir: i32,
    /// A list has been shown: the first one just appears (the page fades in meanwhile).
    shown: bool,
    pub commands: Vec<UiCommand>,
    /// The last failure of what was asked for here.
    failure: Option<Failed>,
    /// Its line, sliding in and out.
    notice: Notice,
    /// The time to lay out and to note failures at; `None` is the wall clock (tests set it).
    pub clock: Option<Instant>,
    /// The list last asked for could not be read (whatever failed since).
    list_failed: bool,
    // Which query the shown list belongs to. The list does not say so; the three fields
    // below work it out, relying on two things `link.rs` does: it answers every `Load`
    // exactly once (`UiEvent::InboxAnswered`), and the answer of one that succeeded comes
    // right after its list (`UiEvent::Inbox`).
    /// Queries of the `Load`s not answered yet, see [`Self::set_data_at`].
    asked: Vec<Query>,
    /// The query of the last answered `Load`: the service link lists by it from then on,
    /// also after a push of the service.
    link_query: Option<Query>,
    /// The query the shown list is known to belong to; `None` after a change of the filters
    /// until their list arrives.
    listed: Option<Query>,
}

fn severity_color(t: &Theme, s: Severity) -> Rgb {
    match s {
        Severity::Critical | Severity::Error => t.status_err,
        Severity::Warning => t.status_warn,
        Severity::Notice | Severity::Info => t.accent.text(t.dark),
        Severity::Debug => t.text_muted,
    }
}

fn severity_label(l: Lang, s: Severity) -> &'static str {
    match s {
        Severity::Critical => tr(l, "嚴重", "Critical"),
        Severity::Error => tr(l, "錯誤", "Error"),
        Severity::Warning => tr(l, "警告", "Warning"),
        Severity::Notice => tr(l, "注意", "Notice"),
        Severity::Info => tr(l, "資訊", "Info"),
        Severity::Debug => tr(l, "偵錯", "Debug"),
    }
}

/// (year, month, day, hour, minute) for Unix seconds shifted by `offset`.
pub fn civil(ts: i64, offset: i64) -> (i64, u32, u32, u32, u32) {
    let t = ts + offset;
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    // Howard Hinnant's days_from_civil inverse.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(mo <= 2);
    (y, mo, d, (secs / 3600) as u32, ((secs % 3600) / 60) as u32)
}

/// Short time for the list: relative when recent, otherwise local date and time.
pub fn when(l: Lang, ts: i64, now: i64, offset: i64) -> String {
    let age = now - ts;
    match (age, l) {
        (a, Lang::Zh) if a < 60 => "剛剛".into(),
        (a, Lang::En) if a < 60 => "just now".into(),
        (a, Lang::Zh) if a < 3600 => format!("{} 分鐘前", a / 60),
        (a, Lang::En) if a < 3600 => format!("{} min ago", a / 60),
        (a, Lang::Zh) if a < 6 * 3600 => format!("{} 小時前", a / 3600),
        (a, Lang::En) if a < 6 * 3600 => format!("{} h ago", a / 3600),
        (a, Lang::Ja) if a < 60 => "たった今".into(),
        (a, Lang::Ja) if a < 3600 => format!("{} 分前", a / 60),
        (a, Lang::Ja) if a < 6 * 3600 => format!("{} 時間前", a / 3600),
        _ => full_time(ts, offset),
    }
}

pub fn full_time(ts: i64, offset: i64) -> String {
    let (y, mo, d, h, mi) = civil(ts, offset);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

impl InboxPage {
    pub fn new(lang: Lang, utc_offset: i64) -> Self {
        Self {
            lang,
            filter: Filter::Inbox,
            items: Vec::new(),
            loaded: false,
            selected: None,
            kept: Vec::new(),
            whole: None,
            whole_asked: None,
            whole_failed: false,
            cut_line: false,
            scroll: 0,
            source: SourceFilter::All,
            level: None,
            search: {
                let mut s = TextInput::new("", 80, ti::any_char);
                // The notification center's search box (Tor ui-design §6.7).
                s.search = true;
                s
            },
            search_focus: false,
            title_search: None,
            chevrons: widgets::Chevrons::default(),
            hovers: widgets::Hovers::default(),
            overflow: Vec::new(),
            menu: None,
            bulk_opened: None,
            confirm_pending: false,
            confirm: None,
            grab: None,
            utc_offset,
            motion: None,
            next_dir: 0,
            shown: false,
            commands: vec![UiCommand::Load(Filter::Inbox.query())],
            failure: None,
            notice: Notice::default(),
            clock: None,
            list_failed: false,
            asked: vec![Filter::Inbox.query()],
            link_query: None,
            listed: None,
        }
    }

    /// The query for everything chosen in the bars.
    pub fn query(&self) -> Query {
        let mut q = self.filter.query();
        q.sources = self.source.sources();
        q.min_severity = self.level;
        let text = self.search.text().trim();
        q.text = (!text.is_empty()).then(|| text.to_string());
        q
    }

    /// The query of the bulk actions: the current one, and only while the list shown is its.
    fn bulk_query(&self) -> Option<Query> {
        let q = self.query();
        (self.listed.as_ref() == Some(&q)).then_some(q)
    }

    /// Asks for the list of the current query.
    fn load(&mut self) {
        let q = self.query();
        self.asked.push(q.clone());
        self.commands.push(UiCommand::Load(q));
    }

    /// The bulk menu's items for the current folder; those for "what is shown" only while
    /// the list shown is the current query's.
    fn bulk_items(&self) -> Vec<(Bulk, String)> {
        let l = self.lang;
        let mut v = vec![(Bulk::ReadAll, tr(l, "全部標為已讀", "Mark all read").to_string())];
        if self.bulk_query().is_none() {
            return v;
        }
        if self.filter != Filter::Archived {
            v.push((
                Bulk::Archive,
                tr(l, "封存篩選結果", "Archive what is shown").to_string(),
            ));
        }
        v.push((
            Bulk::Delete,
            tr(l, "刪除篩選結果…", "Delete what is shown…").to_string(),
        ));
        v
    }

    /// "12 則" when the whole result is loaded, else "全部".
    fn result_count(&self) -> String {
        let l = self.lang;
        if self.items.len() < self.query().limit as usize {
            match l {
                Lang::Zh => format!("{} 則", self.items.len()),
                Lang::En => format!("{}", self.items.len()),
                Lang::Ja => format!("{} 件", self.items.len()),
            }
        } else {
            tr(l, "全部", "all").to_string()
        }
    }

    fn reload(&mut self) {
        self.selected = None;
        self.kept.clear();
        self.scroll = 0;
        self.loaded = false;
        self.list_failed = false;
        self.listed = None;
        self.load();
    }

    pub fn blur(&mut self) -> bool {
        std::mem::replace(&mut self.search_focus, false)
    }

    /// A press: focuses the search box (caret), grabs the scrollbar, or leaves the search box.
    pub fn pointer_down(
        &mut self,
        hit: Option<InboxHit>,
        x: i32,
        y: i32,
        panel: Rect,
        dpi: u32,
        measure: &dyn Measure,
    ) -> bool {
        let lay = self.layout(panel, dpi, measure);
        match hit {
            Some(InboxHit::Search) => {
                self.search_focus = true;
                self.search.click(x, lay.search, false, dpi, measure);
                true
            }
            Some(InboxHit::Scrollbar) => {
                self.blur();
                let (off, grab) = lay.bar.press(y, self.scroll, dpi);
                self.scroll = off;
                self.grab = Some(grab);
                true
            }
            _ => self.blur(),
        }
    }

    /// Pointer moves while pressed: drags the thumb or extends the search selection.
    pub fn drag(&mut self, x: i32, y: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> bool {
        let lay = self.layout(panel, dpi, measure);
        if let Some(g) = self.grab {
            let before = self.scroll;
            self.scroll = lay.bar.offset_at(y - g, dpi);
            return before != self.scroll;
        }
        if self.search_focus {
            self.search.click(x, lay.search, true, dpi, measure);
            return true;
        }
        false
    }

    pub fn release(&mut self) {
        self.grab = None;
        if let Some((_, fl)) = &mut self.menu {
            fl.release();
        }
    }

    /// The pointer was taken away: the thumb and a pressed menu item are let go, the menu
    /// stays open. Returns whether the thumb was held.
    pub fn cancel(&mut self) -> bool {
        let held = self.grab.is_some();
        self.release();
        held
    }

    pub fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    pub fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    /// The trigger was released: opens its menu (or closes it when it is the open one).
    pub fn toggle_menu(&mut self, which: Menu, panel: Rect, dpi: u32, measure: &dyn Measure, now: std::time::Instant) {
        if matches!(self.menu, Some((m, _)) if m == which) {
            self.menu = None;
            return;
        }
        self.blur();
        let lay = self.layout(panel, dpi, measure);
        let l = self.lang;
        let bounds = Rect::new(panel.x, 0, panel.w, panel.h);
        // Actions open a popup menu under the menu button (Tor ui-design §6.4); "cancel" is
        // the first item, nearest the button, so a double click does not delete.
        let icons = |v: Vec<(char, String)>| v.into_iter().map(|(g, t)| (Some(g), t)).collect::<Vec<_>>();
        match which {
            Menu::Bulk => {
                let items = self.bulk_items();
                self.bulk_opened = self.bulk_query();
                // The delete is set apart from the others.
                let sep = items.iter().position(|i| i.0 == Bulk::Delete).into_iter().collect();
                let items = items.into_iter().map(|(b, t)| (b.glyph(), t)).collect();
                let fl = Flyout::popup(lay.read_all, icons(items), sep, bounds, dpi, measure, now);
                self.menu = Some((which, fl));
                return;
            }
            Menu::ConfirmDelete => {
                self.confirm = self.bulk_query();
                if self.confirm.is_none() {
                    self.menu = None;
                    return;
                }
                let items = vec![
                    (GLYPH_CANCEL, tr(l, "取消", "Cancel").to_string()),
                    (
                        Bulk::Delete.glyph(),
                        match l {
                            Lang::Zh => format!("確認刪除（{}，釘選的保留）", self.result_count()),
                            Lang::En => format!("Delete {} (pinned ones stay)", self.result_count()),
                            Lang::Ja => format!("削除する（{}、ピン留めは残す）", self.result_count()),
                        },
                    ),
                ];
                let fl = Flyout::popup(lay.read_all, icons(items), vec![1], bounds, dpi, measure, now);
                self.menu = Some((which, fl));
                return;
            }
            Menu::More => {
                let Some(anchor) = lay.more else { return };
                self.overflow = ACTIONS[lay.actions.len()..].to_vec();
                let items = self
                    .overflow
                    .iter()
                    .map(|a| (None, self.action_label(*a).to_string()))
                    .collect();
                let fl = Flyout::popup(anchor, items, Vec::new(), bounds, dpi, measure, now);
                self.menu = Some((which, fl));
                return;
            }
            Menu::Source | Menu::Level => {}
        }
        let (anchor, items, selected): (Rect, Vec<String>, usize) = match which {
            Menu::Source => (
                lay.source_btn,
                SOURCE_FILTERS.iter().map(|f| f.label(l).to_string()).collect(),
                SOURCE_FILTERS.iter().position(|f| *f == self.source).unwrap_or(0),
            ),
            Menu::Level => (
                lay.level_btn,
                LEVEL_FILTERS.iter().map(|v| level_label(l, *v).to_string()).collect(),
                LEVEL_FILTERS.iter().position(|v| *v == self.level).unwrap_or(0),
            ),
            Menu::Bulk | Menu::ConfirmDelete | Menu::More => return,
        };
        self.menu = Some((which, Flyout::open(anchor, items, selected, bounds, dpi, measure, now)));
    }

    /// Pointer over the open menu.
    pub fn menu_hover(&mut self, x: i32, y: i32, dpi: u32) -> bool {
        let Some((_, fl)) = &mut self.menu else { return false };
        let h = fl.item_at(x, y, dpi);
        std::mem::replace(&mut fl.hover, h) != h
    }

    pub fn menu_press(&mut self, i: usize, now: std::time::Instant) {
        if let Some((_, fl)) = &mut self.menu {
            fl.press(i, now);
        }
    }

    pub fn animating(&self, now: std::time::Instant) -> bool {
        self.menu.as_ref().is_some_and(|(_, f)| f.animating(now))
            || self.chevrons.animating(now)
            || self.hovers.animating(now)
            || self.motion.as_ref().is_some_and(|m| m.spring.animating(now))
            || self.notice.animating(now)
    }

    /// The open menu, over everything else on the page.
    /// The name of the folder button under the pointer (drawn above the list).
    /// The search box in the title bar (Tor ui-design §6.7): drawn outside the page's clip.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_title_search(
        &mut self,
        f: &mut Frame,
        dpi: u32,
        t: &Theme,
        measure: &dyn Measure,
        hover: Option<InboxHit>,
    ) {
        let Some(r) = self.title_search else { return };
        self.search.paint(
            f,
            r,
            self.search_focus,
            hover == Some(InboxHit::Search),
            false,
            tr(self.lang, "搜尋通知", "Search notifications"),
            t,
            dpi,
            measure,
        );
    }

    pub fn paint_tip(
        &self,
        f: &mut Frame,
        panel: Rect,
        dpi: u32,
        t: &Theme,
        measure: &dyn Measure,
        hover: Option<InboxHit>,
    ) {
        if self.menu.is_some() {
            return;
        }
        let Some(InboxHit::Filter(fl)) = hover else { return };
        let lay = self.layout(panel, dpi, measure);
        if let Some((_, r)) = lay.filters.iter().find(|(x, _)| *x == fl) {
            // Left edge on the button's (the buttons start the bar).
            let w = measure.text_width(fl.label(self.lang), Font::Caption) + scale(18, dpi);
            widgets::tooltip(f, Rect::new(r.x, r.y, w, r.h), fl.label(self.lang), t, dpi, measure);
        }
    }

    pub fn paint_menu(&self, f: &mut Frame, t: &Theme, dpi: u32, now: std::time::Instant) {
        if let Some((_, fl)) = &self.menu {
            fl.paint(f, t, dpi, now);
        }
    }

    #[cfg(test)]
    pub fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    pub fn key(&mut self, k: &Key) -> KeyReply {
        if self.menu.is_some() && *k == Key::Escape {
            self.menu = None;
            return KeyReply {
                repaint: true,
                clipboard: None,
            };
        }
        if !self.search_focus {
            return KeyReply::default();
        }
        let mut reply = KeyReply {
            repaint: true,
            clipboard: None,
        };
        match self.search.key(k) {
            Edit::Changed => self.reload(),
            Edit::Cancel => {
                if self.search.text().is_empty() {
                    self.search_focus = false;
                } else {
                    self.search.set_text("");
                    self.reload();
                }
            }
            Edit::Submit => self.search_focus = false,
            Edit::Clipboard(t, cut) => {
                if cut {
                    self.reload();
                }
                reply.clipboard = Some(t);
            }
            Edit::Moved | Edit::Ignored => {}
        }
        reply
    }

    /// Remembers a notification opened (or marked read) here, see [`Self::kept`].
    fn keep(&mut self, n: Notification) {
        if self.filter != Filter::Archived {
            self.kept.retain(|k| k.id != n.id);
            self.kept.push(n);
        }
    }

    /// How a request of this page ended.
    pub fn answered(&mut self, cmd: &UiCommand, r: Result<(), String>) {
        match (cmd, &r) {
            // The click showed it as read already.
            (UiCommand::SetRead(ids, true), Err(_)) => {
                self.kept.retain(|k| !ids.contains(&k.id));
                for n in self.items.iter_mut().filter(|n| ids.contains(&n.id)) {
                    n.read = false;
                }
            }
            // Done, so no longer kept in the list (before the list that follows arrives).
            (
                UiCommand::SetRead(ids, false)
                | UiCommand::Delete(ids)
                | UiCommand::Archive(ids)
                | UiCommand::Unarchive(ids),
                Ok(()),
            ) => self.kept.retain(|k| !ids.contains(&k.id)),
            _ => {}
        }
        if let UiCommand::Load(q) = cmd {
            self.list_failed = r.is_err();
            if let Some(i) = self.asked.iter().position(|a| a == q) {
                self.asked.remove(i);
            }
            self.link_query = Some(q.clone());
            // Its list came right before this answer.
            if r.is_ok() {
                self.listed = Some(q.clone());
            }
        }
        if let UiCommand::Open(id) = cmd {
            // A success comes through [`Self::opened`]; this is a failure, or it is gone.
            self.whole_failed |= self.selected == Some(*id);
            if r.is_ok() {
                self.clear_open_failure();
                return;
            }
        }
        let failed = r.err().map(|e| Failed {
            why: crate::form::reason(&e),
            list: matches!(cmd, UiCommand::Load(_)),
            open: matches!(cmd, UiCommand::Open(_)),
        });
        self.set_failure(failed, self.now());
    }

    fn now(&self) -> Instant {
        self.clock.unwrap_or_else(Instant::now)
    }

    /// Notes the last failure (`None`: over) at `now`; its line comes or goes.
    fn set_failure(&mut self, failed: Option<Failed>, now: Instant) {
        self.notice.set(failed.as_ref().map(|f| f.why.clone()), now);
        self.failure = failed;
    }

    /// The line of the last failure between the bar and the list, laid out from `y` as far
    /// as it has come at `now`.
    fn message(&self, at: (i32, i32, i32), now: Instant, dpi: u32, ms: &dyn Measure) -> Option<Message> {
        let t = self.notice.shown(now)?;
        let (x, y, cw) = at;
        let text = operation_failed_text(self.lang, self.notice.last());
        let (row, clip) = message_row(x, y, cw, &text, None, dpi, ms).reveal(at, t);
        Some(Message {
            row,
            text,
            clip,
            alpha: reveal_alpha(t),
        })
    }

    /// A notification asked for with [`UiCommand::Open`].
    pub fn opened(&mut self, n: Notification) {
        self.clear_open_failure();
        if self.selected == Some(n.id) {
            self.whole = Some(n);
            self.whole_failed = false;
        }
    }

    /// Fetching a body worked: only a failure of that is over, not one of something else.
    fn clear_open_failure(&mut self) {
        if self.failure.as_ref().is_some_and(|f| f.open) {
            self.set_failure(None, self.now());
        }
    }

    /// The whole of the selected notification, once it is there.
    fn whole_of(&self, n: &Notification) -> Option<&Notification> {
        let same = |w: &&Notification| (w.id, w.received_at) == (n.id, n.received_at);
        self.whole.as_ref().filter(same)
    }

    /// Asks for all of the selected notification when the list has only the beginning of it.
    /// Once: after a failure only opening it again does (the list may come every second).
    fn ask_whole(&mut self) {
        let Some(n) = self.selected_item().filter(|n| n.body_cut) else {
            return;
        };
        let id = n.id;
        let missing = self.whole_of(n).is_none();
        self.cut_line = true;
        if missing && self.whole_asked != Some(id) {
            self.whole_asked = Some(id);
            self.whole_failed = false;
            self.commands.push(UiCommand::Open(id));
        }
    }

    /// New list from the service (for the current filter). Notifications opened here keep
    /// their place: still listed under "Unread", still among the unread ones in the inbox.
    pub fn set_data(&mut self, items: Vec<Notification>) {
        self.set_data_at(items, Instant::now());
    }

    /// [`Self::set_data`] at `now`: the change animates from what is shown at `now`.
    pub fn set_data_at(&mut self, mut items: Vec<Notification>, now: Instant) {
        if self.filter != Filter::Archived {
            // Unread again (marked so here or elsewhere): nothing to keep.
            self.kept.retain(|k| !items.iter().any(|n| n.id == k.id && !n.read));
            for k in &self.kept {
                if !items.iter().any(|n| n.id == k.id) {
                    items.push(k.clone());
                }
            }
            let kept: std::collections::HashSet<i64> = self.kept.iter().map(|k| k.id).collect();
            items.sort_by_key(|n| (n.read && !kept.contains(&n.id), std::cmp::Reverse(n.id)));
        }
        self.start_motion(&items, now);
        self.items = items;
        // A list does not say which query it answers. It is either that of a `Load` (whose
        // answer follows it) or, after a push of the service, that of the last answered one.
        self.listed = self
            .link_query
            .clone()
            .filter(|link| self.asked.iter().all(|a| a == link));
        self.list_failed = false;
        if self.failure.as_ref().is_some_and(|f| f.list) {
            self.set_failure(None, now);
        }
        self.loaded = true;
        if self.selected.is_some_and(|id| !self.items.iter().any(|n| n.id == id)) {
            self.selected = None;
        }
        self.ask_whole();
    }

    /// Starts the animation from the rows shown at `now` to `items` (nothing when the first
    /// list arrives or the rows stay where they are).
    fn start_motion(&mut self, items: &[Notification], now: Instant) {
        let dir = match std::mem::take(&mut self.next_dir) {
            0 => 1,
            d => d,
        };
        if !std::mem::replace(&mut self.shown, true) {
            return;
        }
        let shown: HashMap<i64, f32> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let slot = self.motion.as_ref().map_or(i as f32, |m| m.place(n.id, i, now).0);
                (n.id, slot)
            })
            .collect();
        let leaving: Vec<(Notification, f32)> = self
            .items
            .iter()
            .filter(|n| !items.iter().any(|x| x.id == n.id))
            .map(|n| (n.clone(), shown[&n.id]))
            .collect();
        let still = leaving.is_empty()
            && items.len() == self.items.len()
            && items
                .iter()
                .enumerate()
                .all(|(i, n)| shown.get(&n.id) == Some(&(i as f32)));
        if still {
            return;
        }
        let mut spring = TimedSpring::critical(0.0);
        spring.set_target(1.0, now);
        self.motion = Some(ListMotion {
            spring,
            from: shown,
            dir,
            leaving,
        });
    }

    fn selected_item(&self) -> Option<&Notification> {
        self.selected.and_then(|id| self.items.iter().find(|n| n.id == id))
    }

    fn layout(&self, panel: Rect, dpi: u32, measure: &dyn Measure) -> Layout {
        self.layout_at(panel, dpi, measure, self.now())
    }

    fn layout_at(&self, panel: Rect, dpi: u32, measure: &dyn Measure, now: Instant) -> Layout {
        let s = |v| scale(v, dpi);
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let bar_y = s(m::FIRST_CARD_Y);
        let bar_h = s(32);
        let mut fx = x;
        let mut filters = Vec::new();
        // Folder switch: icons; the name shows in a tooltip (doc §9.1).
        for f in FILTERS {
            let w = s(40);
            filters.push((f, Rect::new(fx, bar_y, w, bar_h)));
            fx += w + s(2);
        }
        let refresh_w = measure.text_width(tr(self.lang, "重新整理", "Refresh"), Font::Body) + s(24);
        let refresh = Rect::new(x + cw - refresh_w, bar_y, refresh_w, bar_h);
        // A menu button (Tor ui-design §6.5): 28 high, centred on the bar.
        let ra_w = widgets::menu_button_width(tr(self.lang, "批次動作", "Bulk actions"), dpi, measure);
        let read_all = Rect::new(
            refresh.x - s(9) - ra_w,
            bar_y + (bar_h - s(m::FLAT_BUTTON_H)) / 2,
            ra_w,
            s(m::FLAT_BUTTON_H),
        );

        // Right side: source and level menus, a divider, then the actions (§9.1).
        // Drop-down triggers are 28 high (Tor ui-design §6.3), centred on the bar.
        let ty = bar_y + (bar_h - s(28)) / 2;
        let lw = flyout::trigger_width(level_label(self.lang, self.level), dpi, measure);
        let level_btn = Rect::new(read_all.x - s(9) - lw, ty, lw, s(28));
        let sw = flyout::trigger_width(self.source.label(self.lang), dpi, measure);
        let source_btn = Rect::new(level_btn.x - s(4) - sw, ty, sw, s(28));
        // The search box is in the title bar (Tor ui-design §7.1); none while it has no room.
        let search = self.title_search.unwrap_or_default();
        // The line of a failure moves the list down.
        let message = self.message((x, bar_y + bar_h, cw), now, dpi, measure);
        let top = message.as_ref().map_or(bar_y + bar_h, |msg| msg.row.bottom) + s(m::CARD_GAP);
        let bottom = panel.bottom() - s(m::CONTENT_LEFT_PAD);
        let h = (bottom - top).max(s(120));
        let list_w = (cw * 55 / 100).max(s(260));
        let list = Rect::new(x, top, list_w, h);
        let detail = Rect::new(
            x + list_w + s(m::CARD_GAP),
            top,
            (cw - list_w - s(m::CARD_GAP)).max(0),
            h,
        );

        let pad = s(m::CARD_PAD);
        let mut actions = Vec::new();
        let mut ax = detail.x + pad;
        let ay = detail.y + s(104);
        // What does not fit goes behind a ⋯ button (28 × 26, Tor ui-design §6.5).
        let more_w = s(28);
        for (k, a) in ACTIONS.into_iter().enumerate() {
            let w = measure.text_width(self.action_label(a), Font::Body) + s(24);
            let end = if k + 1 < ACTIONS.len() {
                detail.right() - pad - more_w - s(8)
            } else {
                detail.right() - pad
            };
            if ax + w > end {
                break;
            }
            actions.push((a, Rect::new(ax, ay, w, s(30))));
            ax += w + s(8);
        }
        let more = (actions.len() < ACTIONS.len()).then(|| Rect::new(ax, ay + s(2), more_w, s(26)));
        let row_h = s(62);
        let inner = list.inflate(-1);
        let vpad = s(4);
        let view = inner.h - 2 * vpad;
        let bar = ScrollBar {
            track: Rect::new(
                list.right() - s(m::SCROLLBAR_W) - s(3),
                list.y + s(4),
                s(m::SCROLLBAR_W) - s(2),
                list.h - s(8),
            ),
            content: self.items.len() as i32 * row_h,
            view,
        };
        // Rows stop short of the scrollbar when there is one.
        let gutter = if bar.needed() { s(m::SCROLLBAR_W) + s(4) } else { 0 };
        let rows = Rect::new(inner.x, inner.y + vpad, inner.w - gutter, view);
        Layout {
            filters,
            search,
            source_btn,
            level_btn,
            read_all,
            refresh,
            list,
            detail,
            actions,
            more,
            row_h,
            rows,
            bar,
            message,
        }
    }

    fn action_label(&self, a: Action) -> &'static str {
        let l = self.lang;
        let n = self.selected_item();
        match a {
            Action::ToggleRead if n.is_some_and(|n| n.read) => tr(l, "標為未讀", "Mark unread"),
            Action::ToggleRead => tr(l, "標為已讀", "Mark read"),
            Action::TogglePin if n.is_some_and(|n| n.pinned) => tr(l, "取消釘選", "Unpin"),
            Action::TogglePin => tr(l, "釘選", "Pin"),
            Action::ToggleArchive if n.is_some_and(|n| n.folder == Folder::Archived) => {
                tr(l, "移回收件匣", "Unarchive")
            }
            Action::ToggleArchive => tr(l, "封存", "Archive"),
            Action::Delete => tr(l, "刪除", "Delete"),
        }
    }

    fn clamp_scroll(&mut self, lay: &Layout) {
        self.scroll = self.scroll.clamp(0, lay.bar.max());
    }

    pub fn hit(&self, x: i32, y: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> Option<InboxHit> {
        // An open menu takes the pointer.
        if let Some((_, fl)) = &self.menu {
            return fl.item_at(x, y, dpi).map(InboxHit::MenuItem);
        }
        let lay = self.layout(panel, dpi, measure);
        if let Some((f, _)) = lay.filters.iter().find(|(_, r)| r.contains(x, y)) {
            return Some(InboxHit::Filter(*f));
        }
        if lay.read_all.contains(x, y) {
            return Some(InboxHit::MenuButton(Menu::Bulk));
        }
        if lay.refresh.contains(x, y) {
            return Some(InboxHit::Refresh);
        }
        if lay.search.contains(x, y) {
            return Some(InboxHit::Search);
        }
        if lay.source_btn.contains(x, y) {
            return Some(InboxHit::MenuButton(Menu::Source));
        }
        if lay.level_btn.contains(x, y) {
            return Some(InboxHit::MenuButton(Menu::Level));
        }
        if lay.bar.needed() && lay.bar.hit_area(dpi).contains(x, y) {
            return Some(InboxHit::Scrollbar);
        }
        if self.selected_item().is_some() {
            if let Some((a, _)) = lay.actions.iter().find(|(_, r)| r.contains(x, y)) {
                return Some(InboxHit::Action(*a));
            }
            if lay.more.is_some_and(|r| r.contains(x, y)) {
                return Some(InboxHit::MenuButton(Menu::More));
            }
        }
        if lay.rows.contains(x, y) {
            let idx = (y - lay.rows.y + self.scroll) / lay.row_h;
            return Some(match self.items.get(idx.max(0) as usize) {
                Some(n) if idx >= 0 => InboxHit::Row(n.id),
                _ => InboxHit::List,
            });
        }
        if lay.list.contains(x, y) {
            return Some(InboxHit::List);
        }
        None
    }

    /// Acts on a completed click.
    pub fn click(&mut self, hit: InboxHit) {
        match hit {
            InboxHit::Filter(f) if f != self.filter => {
                // The new folder's list comes from its side (收件匣 → 未讀 → 封存).
                let pos = |x: Filter| FILTERS.iter().position(|y| *y == x).unwrap_or(0);
                self.next_dir = if pos(f) > pos(self.filter) { 1 } else { -1 };
                self.filter = f;
                self.reload();
            }
            InboxHit::MenuItem(i) => {
                if let Some((menu, _)) = self.menu.take() {
                    match menu {
                        Menu::Source => {
                            let sf = SOURCE_FILTERS[i.min(SOURCE_FILTERS.len() - 1)];
                            if sf != self.source {
                                self.source = sf;
                                self.reload();
                            }
                        }
                        Menu::Level => {
                            let lv = LEVEL_FILTERS[i.min(LEVEL_FILTERS.len() - 1)];
                            if lv != self.level {
                                self.level = lv;
                                self.reload();
                            }
                        }
                        // "Mark all read" is always the first item. The others act only while
                        // the list is the one the menu was opened for: then the items are the
                        // same as well (they follow from the query).
                        Menu::Bulk => {
                            let opened_for = self.bulk_opened.take();
                            let query = self.bulk_query().filter(|q| opened_for.as_ref() == Some(q));
                            match (self.bulk_items().get(i).map(|b| b.0), query) {
                                (Some(Bulk::ReadAll), _) => self.commands.push(UiCommand::MarkAllRead),
                                (Some(Bulk::Archive), Some(q)) => {
                                    self.commands.push(UiCommand::ArchiveMatching(q));
                                    self.selected = None;
                                }
                                (Some(Bulk::Delete), Some(_)) => self.confirm_pending = true,
                                _ => {}
                            }
                        }
                        Menu::More => {
                            if let Some(a) = self.overflow.get(i).copied() {
                                self.click(InboxHit::Action(a));
                            }
                        }
                        Menu::ConfirmDelete => {
                            if let (1, Some(q)) = (i, self.confirm.take()) {
                                self.commands.push(UiCommand::DeleteMatching(q));
                                self.selected = None;
                            }
                        }
                    }
                }
            }
            InboxHit::Filter(_) | InboxHit::MenuButton(_) | InboxHit::List | InboxHit::Search | InboxHit::Scrollbar => {
            }
            InboxHit::Refresh => {
                self.kept.clear();
                self.set_failure(None, self.now());
                self.list_failed = false;
                self.load();
            }
            InboxHit::Row(id) => {
                if self.selected != Some(id) {
                    self.whole = None;
                    self.whole_failed = false;
                    self.cut_line = false;
                }
                self.selected = Some(id);
                self.whole_asked = None;
                // Opening an unread notification marks it read, like a mail client.
                if let Some(n) = self.items.iter_mut().find(|n| n.id == id) {
                    if !n.read {
                        n.read = true;
                        let opened = n.clone();
                        self.keep(opened);
                        self.commands.push(UiCommand::SetRead(vec![id], true));
                    }
                }
                self.ask_whole();
            }
            InboxHit::Action(a) => {
                let Some(n) = self.selected_item().cloned() else { return };
                let ids = vec![n.id];
                match a {
                    Action::ToggleRead if !n.read => self.keep(Notification {
                        read: true,
                        ..n.clone()
                    }),
                    // Kept in the list until the service has done it ([`Self::answered`]).
                    _ => {}
                }
                self.commands.push(match a {
                    Action::ToggleRead => UiCommand::SetRead(ids, !n.read),
                    Action::TogglePin => UiCommand::SetPinned(ids, !n.pinned),
                    Action::ToggleArchive if n.folder == Folder::Archived => UiCommand::Unarchive(ids),
                    Action::ToggleArchive => UiCommand::Archive(ids),
                    Action::Delete => UiCommand::Delete(ids),
                });
                if matches!(a, Action::Delete | Action::ToggleArchive) {
                    self.selected = None;
                }
            }
        }
    }

    pub fn wheel(&mut self, delta: i32, x: i32, y: i32, panel: Rect, dpi: u32, measure: &dyn Measure) -> bool {
        let lay = self.layout(panel, dpi, measure);
        if !lay.list.contains(x, y) && !lay.bar.hit_area(dpi).contains(x, y) {
            return false;
        }
        let before = self.scroll;
        self.scroll -= delta * scale(m::WHEEL_STEP, dpi) / 120;
        self.clamp_scroll(&lay);
        before != self.scroll
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        f: &mut Frame,
        panel: Rect,
        dpi: u32,
        t: &Theme,
        measure: &dyn Measure,
        hover: Option<InboxHit>,
        pressed: Option<InboxHit>,
        now: Instant,
    ) {
        let l = self.lang;
        let lay = self.layout_at(panel, dpi, measure, now);
        self.clamp_scroll(&lay);
        if self.motion.as_ref().is_some_and(|m| !m.spring.animating(now)) {
            self.motion = None;
        }
        let bulk_open = matches!(self.menu, Some((Menu::Bulk | Menu::ConfirmDelete, _)));
        let menu_is = |m: Menu| matches!(self.menu, Some((x, _)) if x == m);
        let (source_open, level_open) = (menu_is(Menu::Source), menu_is(Menu::Level));
        let chevron_bulk = self.chevrons.progress("bulk", bulk_open, now);
        let chevron_source = self.chevrons.progress("source", source_open, now);
        let chevron_level = self.chevrons.progress("level", level_open, now);
        let s = |v| scale(v, dpi);
        let state = |h: InboxHit| {
            if pressed == Some(h) {
                Interaction::Pressed
            } else if hover == Some(h) {
                Interaction::Hover
            } else {
                Interaction::Normal
            }
        };

        // Command bar: filter segments + actions (doc §8.1 segmented, §9.1 subtle buttons).
        for (fl, r) in &lay.filters {
            let st = state(InboxHit::Filter(*fl));
            if *fl == self.filter {
                // Selected: a light fill, accent glyph and a short accent bar underneath.
                f.round_rect(*r, s(4) as f32, t.btn_hover_bg, 1.0, None);
                f.glyph(*r, fl.glyph(), 14, t.accent.base);
                let bw = s(16);
                f.round_rect(
                    Rect::new(r.x + (r.w - bw) / 2, r.bottom() - s(3), bw, s(3)),
                    s(1) as f32 + 0.5,
                    t.accent.base,
                    1.0,
                    None,
                );
                if st == Interaction::Pressed {
                    widgets::press_overlay(f, *r, t, dpi);
                }
            } else {
                widgets::icon_button(f, *r, fl.glyph(), st, t, dpi);
            }
        }
        let bulk_state = state(InboxHit::MenuButton(Menu::Bulk));
        let bulk_hover = self.hovers.amount(
            "bulk",
            bulk_open || matches!(bulk_state, Interaction::Hover | Interaction::Pressed),
            now,
        );
        widgets::menu_button_with(
            f,
            lay.read_all,
            GLYPH_BULK,
            tr(l, "批次動作", "Bulk actions"),
            bulk_state,
            bulk_hover,
            chevron_bulk,
            t,
            dpi,
        );
        let div_x = lay.refresh.x - s(5);
        f.rect(
            Rect::new(div_x, lay.refresh.y + s(8), 1, lay.refresh.h - s(16)),
            t.divider,
            1.0,
        );
        widgets::subtle_button(
            f,
            lay.refresh,
            tr(l, "重新整理", "Refresh"),
            state(InboxHit::Refresh),
            t,
            dpi,
        );

        // Second bar.
        let open = |m: Menu| matches!(self.menu, Some((x, _)) if x == m);
        flyout::trigger(
            f,
            lay.source_btn,
            self.source.label(l),
            state(InboxHit::MenuButton(Menu::Source)),
            open(Menu::Source),
            chevron_source,
            t,
            dpi,
        );
        flyout::trigger(
            f,
            lay.level_btn,
            level_label(l, self.level),
            state(InboxHit::MenuButton(Menu::Level)),
            open(Menu::Level),
            chevron_level,
            t,
            dpi,
        );
        // Divider between the filter group and the actions (§9.1).
        f.rect(
            Rect::new(lay.read_all.x - s(5), lay.read_all.y + s(8), 1, lay.read_all.h - s(16)),
            t.divider,
            1.0,
        );

        if let Some(Message { row, text, clip, alpha }) = &lay.message {
            let mut line = Frame::default();
            if row.lines > 1 {
                line.paragraph(row.text, text, Font::Caption, t.status_err);
            } else {
                line.text(row.text, text, Font::Caption, t.status_err, Align::Left);
            }
            line.fade(*alpha);
            f.append_clipped(line, *clip);
        }

        // List.
        widgets::card(f, lay.list, t, dpi);
        let inner = lay.rows;
        f.clip(Some(inner));
        if self.items.is_empty() {
            let filtered = self.source != SourceFilter::All || self.level.is_some() || !self.search.text().is_empty();
            let msg = if self.loaded && filtered {
                tr(l, "沒有符合篩選條件的通知", "Nothing matches the filters")
            } else if self.loaded {
                tr(l, "沒有通知", "No notifications")
            } else if self.list_failed {
                "" // Not on its way; the line above says what failed.
            } else {
                tr(l, "載入中…", "Loading…")
            };
            f.text(inner, msg, Font::Body, t.text_muted, Align::Center);
        }
        let unix_now = now_unix();
        let pad = s(14);
        // Every row where it is drawn now: (row, slot, offset in row widths, opacity, index);
        // rows leaving the list have no index.
        let mut rows: Vec<(&Notification, f32, f32, f32, Option<usize>)> = Vec::new();
        match &self.motion {
            Some(mo) => {
                let e = mo.spring.value(now).clamp(0.0, 1.0);
                for (n, slot) in &mo.leaving {
                    rows.push((n, *slot, -(mo.dir as f32) * e, 1.0 - e, None));
                }
                for (i, n) in self.items.iter().enumerate() {
                    let (slot, dx, a) = mo.place(n.id, i, now);
                    rows.push((n, slot, dx, a, Some(i)));
                }
            }
            None => {
                let first = (self.scroll / lay.row_h).max(0) as usize;
                let visible = (inner.h / lay.row_h + 2) as usize;
                for (i, n) in self.items.iter().enumerate().skip(first).take(visible) {
                    rows.push((n, i as f32, 0.0, 1.0, Some(i)));
                }
            }
        }
        for (n, slot, dx, alpha, index) in rows {
            let y = inner.y + (slot * lay.row_h as f32).round() as i32 - self.scroll;
            if y + lay.row_h <= inner.y || y >= inner.bottom() || alpha <= 0.0 {
                continue;
            }
            // Each row on its own, so it can move and fade as a whole.
            let mut rf = Frame::default();
            {
                let f = &mut rf;
                let row = Rect::new(inner.x, y, inner.w, lay.row_h);
                let selected = self.selected == Some(n.id);
                if selected {
                    f.rect(row, t.accent.tint(t.dark), 1.0);
                    f.pill(
                        Rect::new(row.x + s(3), row.y + (row.h - s(16)) / 2, s(3).max(2), s(16)),
                        t.accent.base,
                        1.0,
                    );
                } else if hover == Some(InboxHit::Row(n.id)) {
                    f.rect(row, t.overlay, t.rail_alphas().0 * 0.6);
                }
                let dot_x = row.x + pad + s(4);
                f.circle(
                    dot_x as f32,
                    (row.y + s(20)) as f32,
                    s(4) as f32,
                    severity_color(t, n.severity),
                    1.0,
                );
                let tx = row.x + pad + s(16);
                let time = when(l, n.received_at, unix_now, self.utc_offset);
                let time_w = measure.text_width(&time, Font::Caption);
                let right = row.right() - pad;
                f.text(
                    Rect::new(right - time_w, row.y + s(10), time_w, s(20)),
                    &time,
                    Font::Caption,
                    t.text_muted,
                    Align::Right,
                );
                let mut title_right = right - time_w - s(8);
                if n.pinned {
                    f.glyph(
                        Rect::new(title_right - s(16), row.y + s(10), s(16), s(20)),
                        '\u{E718}',
                        12,
                        t.text_muted,
                    );
                    title_right -= s(20);
                }
                let title_font = if n.read { Font::Body } else { Font::BodyStrong };
                let title_color = if n.read { t.text_secondary } else { t.text_bright };
                f.text(
                    Rect::new(tx, row.y + s(10), (title_right - tx).max(0), s(20)),
                    &n.title,
                    title_font,
                    title_color,
                    Align::Left,
                );
                let snippet = format!("{} · {}  {}", source_label(l, n.source), n.origin, first_line(&n.body));
                f.text(
                    Rect::new(tx, row.y + s(32), (right - tx).max(0), s(18)),
                    snippet,
                    Font::Caption,
                    t.text_muted,
                    Align::Left,
                );
                if pressed == Some(InboxHit::Row(n.id)) {
                    widgets::press_overlay(f, row, t, dpi);
                }
                if index.is_none_or(|i| i + 1 < self.items.len()) {
                    f.rect(
                        Rect::new(row.x + pad, row.bottom() - 1, row.w - 2 * pad, 1),
                        t.divider,
                        1.0,
                    );
                }
            }
            rf.translate((dx * inner.w as f32).round() as i32, 0);
            rf.fade(alpha);
            f.append(rf);
        }
        f.clip(None);
        let active = self.grab.is_some() || hover == Some(InboxHit::Scrollbar);
        lay.bar.paint(f, self.scroll, active, t, dpi);

        // Detail pane.
        if lay.detail.w <= 0 {
            return;
        }
        widgets::card(f, lay.detail, t, dpi);
        let d = lay.detail;
        let pad = s(m::CARD_PAD);
        let Some(n) = self.selected_item().cloned() else {
            f.text(
                d,
                tr(l, "選擇一則通知以檢視內容", "Select a notification"),
                Font::Body,
                t.text_muted,
                Align::Center,
            );
            return;
        };
        f.clip(Some(d.inflate(-1)));
        let w = d.w - 2 * pad;
        f.text(
            Rect::new(d.x + pad, d.y + s(14), w, s(26)),
            &n.title,
            Font::CardTitle,
            t.text_primary,
            Align::Left,
        );
        let meta1 = format!(
            "{}  ·  {}",
            full_time(n.received_at, self.utc_offset),
            severity_label(l, n.severity)
        );
        let meta2 = format!("{} · {}", source_label(l, n.source), n.origin);
        f.circle(
            (d.x + pad + s(4)) as f32,
            (d.y + s(54)) as f32,
            s(4) as f32,
            severity_color(t, n.severity),
            1.0,
        );
        f.text(
            Rect::new(d.x + pad + s(14), d.y + s(44), w - s(14), s(20)),
            meta1,
            Font::Caption,
            t.text_muted,
            Align::Left,
        );
        f.text(
            Rect::new(d.x + pad, d.y + s(66), w, s(20)),
            meta2,
            Font::Caption,
            t.text_muted,
            Align::Left,
        );
        if let Some(r) = lay.more {
            widgets::icon_button(f, r, GLYPH_MORE, state(InboxHit::MenuButton(Menu::More)), t, dpi);
        }
        for (a, r) in &lay.actions {
            let primary = false;
            widgets::button(
                f,
                *r,
                self.action_label(*a),
                primary,
                state(InboxHit::Action(*a)),
                t,
                dpi,
            );
        }
        let mut body_y = d.y + s(150);
        f.rect(Rect::new(d.x + pad, body_y - s(12), w, 1), t.divider, 1.0);
        let text = self.whole_of(&n).unwrap_or(&n);
        if text.body_cut {
            // Never shown as if it were all, however long the answer takes.
            let (note, color) = if self.whole_failed {
                (tr(l, "僅顯示前段內容", "Only the beginning is shown"), t.status_warn)
            } else {
                (tr(l, "載入中…", "Loading…"), t.text_muted)
            };
            f.text(
                Rect::new(d.x + pad, body_y - s(4), w, s(20)),
                note,
                Font::Caption,
                color,
                Align::Left,
            );
        }
        if text.body_cut || self.cut_line {
            body_y += s(22);
        }
        let body = if text.body.trim().is_empty() {
            tr(l, "（沒有內容）", "(no content)").to_string()
        } else {
            text.body.clone()
        };
        f.paragraph(
            Rect::new(d.x + pad, body_y, w, (d.bottom() - body_y - pad).max(0)),
            body,
            Font::Body,
            t.text_secondary,
        );
        f.clip(None);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nlm_core::notification::Source;
    use nlm_fluent::frame::{ApproxMeasure, Op};
    use nlm_fluent::theme::Accent;

    pub(crate) fn n(id: i64, read: bool) -> Notification {
        Notification {
            id,
            received_at: 1_800_000_000,
            source: Source::Smtp,
            origin: "192.168.137.92".into(),
            severity: Severity::Warning,
            title: format!("n{id}"),
            body: "\n  Disk 3 SMART warning\nmore".into(),
            body_cut: false,
            tags: vec![],
            folder: Folder::Inbox,
            read,
            pinned: false,
            read_at: None,
            archived_at: None,
            dedupe_key: None,
        }
    }

    const PANEL: Rect = Rect::new(195, 0, 945, 860);

    /// Where each row's title is drawn: title → (x, y, alpha).
    fn titles(p: &mut InboxPage, now: Instant) -> std::collections::HashMap<String, (i32, i32, f32)> {
        let m = ApproxMeasure { dpi: 96 };
        let t = Theme::new(true, Accent::default());
        let mut f = Frame::default();
        p.paint(&mut f, PANEL, 96, &t, &m, None, None, now);
        f.ops
            .iter()
            .filter_map(|op| match op {
                Op::Text(x) if x.text.starts_with('n') && x.text[1..].parse::<i64>().is_ok() => {
                    Some((x.text.clone(), (x.rect.x, x.rect.y, x.alpha)))
                }
                _ => None,
            })
            .collect()
    }

    /// A new notification slides into the list (from the right) while the ones already there
    /// move down to their new places; nothing jumps.
    #[test]
    fn new_notifications_slide_in() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data_at(vec![n(2, true), n(1, true)], t0);
        assert!(!p.animating(t0), "the first list just appears");
        let rest = titles(&mut p, at(1));
        let (x0, y2, _) = rest["n2"];
        let y1 = rest["n1"].1;
        let row = y1 - y2;
        assert!(row > 0);
        p.set_data_at(vec![n(3, false), n(2, true), n(1, true)], at(1000));
        assert!(p.animating(at(1000)));
        let start = titles(&mut p, at(1000));
        assert_eq!(start["n2"].1, y2, "old rows start where they were");
        assert_eq!(start["n1"].1, y1);
        assert!(!start.contains_key("n3"), "the new one is not visible yet");
        // One frame later it is just inside, at the right and nearly transparent.
        let (nx, ny, na) = titles(&mut p, at(1016))["n3"];
        assert!(
            nx > x0 + 100 && na < 0.2,
            "the new one starts off to the right: {:?}",
            start["n3"]
        );
        assert_eq!(ny, y2, "in its own slot");
        let mid = titles(&mut p, at(1120));
        assert!(mid["n2"].1 > y2 && mid["n2"].1 < y2 + row, "moving down: {mid:?}");
        assert!(mid["n3"].0 < nx && mid["n3"].0 > x0);
        let end = at(4000);
        assert!(!p.animating(end));
        let done = titles(&mut p, end);
        assert_eq!(done["n3"], (x0, y2, 1.0));
        assert_eq!(done["n2"].1, y2 + row);
        assert_eq!(done["n1"].1, y1 + row);
    }

    /// The texts of the detail pane (those below its title).
    fn detail_texts(p: &mut InboxPage) -> Vec<String> {
        let m = ApproxMeasure { dpi: 96 };
        let t = Theme::new(true, Accent::default());
        let detail = p.layout(PANEL, 96, &m).detail;
        let mut f = Frame::default();
        p.paint(&mut f, PANEL, 96, &t, &m, None, None, Instant::now());
        f.ops
            .iter()
            .filter_map(|op| match op {
                Op::Text(x) if x.rect.x >= detail.x => Some(x.text.clone()),
                _ => None,
            })
            .collect()
    }

    fn cut(id: i64) -> Notification {
        Notification {
            body: "the beginning…".into(),
            body_cut: true,
            ..n(id, true)
        }
    }

    fn opens(p: &mut InboxPage) -> Vec<i64> {
        std::mem::take(&mut p.commands)
            .into_iter()
            .filter_map(|c| match c {
                UiCommand::Open(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    /// A body the list has only the beginning of: opening the notification asks for all of
    /// it. While that is on its way nothing flashes; only a failure says that it is not all.
    #[test]
    fn a_cut_body_is_marked_and_fetched_when_opened() {
        let note = |p: &mut InboxPage| detail_texts(p).iter().any(|t| t.contains("僅顯示前段內容"));
        let loading = |p: &mut InboxPage| detail_texts(p).iter().any(|t| t == "載入中…");
        let shows = |p: &mut InboxPage, s: &str| detail_texts(p).iter().any(|t| t == s);
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data(vec![cut(2), n(1, true)]);
        assert!(opens(&mut p).is_empty(), "nothing is open yet");
        p.click(InboxHit::Row(1));
        assert!(
            !note(&mut p) && !loading(&mut p) && opens(&mut p).is_empty(),
            "a whole one"
        );
        p.click(InboxHit::Row(2));
        assert_eq!(opens(&mut p), [2]);
        // The answer may take long (another request waits for the UAC prompt).
        assert!(!note(&mut p) && loading(&mut p) && shows(&mut p, "the beginning…"));
        // A push lists again: not asked for once more.
        p.set_data(vec![cut(2), n(1, true)]);
        assert!(opens(&mut p).is_empty());
        // An answer for another one changes nothing.
        p.opened(n(1, true));
        assert!(loading(&mut p) && shows(&mut p, "the beginning…"));
        let whole = Notification {
            body: "the beginning and the end".into(),
            ..n(2, true)
        };
        p.opened(whole);
        assert!(!note(&mut p) && !loading(&mut p) && shows(&mut p, "the beginning and the end"));
        // It stays when the list, still cut, comes again.
        p.set_data(vec![n(3, true), cut(2), n(1, true)]);
        assert!(!note(&mut p) && shows(&mut p, "the beginning and the end"));
        assert!(opens(&mut p).is_empty());
        // Another one was opened meanwhile: asked for again on the way back.
        p.click(InboxHit::Row(1));
        assert!(!note(&mut p) && !shows(&mut p, "the beginning and the end"));
        p.click(InboxHit::Row(2));
        assert_eq!(opens(&mut p), [2]);
    }

    /// It could not be fetched: the pane goes on saying so, and opening it again asks again.
    #[test]
    fn a_cut_body_that_cannot_be_fetched_stays_marked() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data(vec![cut(2)]);
        p.click(InboxHit::Row(2));
        assert_eq!(opens(&mut p), [2]);
        p.answered(&UiCommand::Open(2), Err("pipe".into()));
        p.set_data(vec![cut(2)]);
        assert!(opens(&mut p).is_empty(), "not over and over");
        assert!(detail_texts(&mut p).iter().any(|t| t.contains("僅顯示前段內容")));
        p.click(InboxHit::Row(2));
        assert_eq!(opens(&mut p), [2]);
        let noted = |p: &mut InboxPage| detail_texts(p).iter().any(|t| t.contains("僅顯示前段內容"));
        assert!(
            !noted(&mut p) && detail_texts(&mut p).iter().any(|t| t == "載入中…"),
            "asked again"
        );
        // It works this time: neither the note nor the failure stays.
        assert!(p.failure.is_some());
        p.opened(n(2, true));
        assert!(p.failure.is_none() && !noted(&mut p));
        // Gone meanwhile (an answer without it): not shown as if it were all.
        p.click(InboxHit::Row(2));
        p.whole = None;
        p.answered(&UiCommand::Open(2), Ok(()));
        assert!(noted(&mut p));
    }

    /// The line above a cut body keeps its room while the notification stays open: the body
    /// does not move when the answer, a failure or a list without the cut comes.
    #[test]
    fn the_body_stays_in_place_while_it_is_fetched() {
        let body_y = |p: &mut InboxPage, body: &str| {
            let m = ApproxMeasure { dpi: 96 };
            let t = Theme::new(true, Accent::default());
            let detail = p.layout(PANEL, 96, &m).detail;
            let mut f = Frame::default();
            p.paint(&mut f, PANEL, 96, &t, &m, None, None, Instant::now());
            let y = f.ops.iter().find_map(|op| match op {
                Op::Text(x) if x.rect.x >= detail.x && x.text == body => Some(x.rect.y),
                _ => None,
            });
            y.expect("the body is shown")
        };
        let whole = || Notification {
            body: "all".into(),
            ..n(2, true)
        };
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data(vec![
            cut(2),
            Notification {
                body: "short".into(),
                ..n(1, true)
            },
        ]);
        p.click(InboxHit::Row(2));
        let y = body_y(&mut p, "the beginning…");
        p.answered(&UiCommand::Open(2), Err("pipe".into()));
        // The line of the failure moves the whole pane; it is over here.
        p.failure = None;
        p.notice = Default::default();
        assert_eq!(body_y(&mut p, "the beginning…"), y);
        p.opened(whole());
        assert_eq!(body_y(&mut p, "all"), y);
        p.set_data(vec![whole()]);
        assert_eq!(body_y(&mut p, "all"), y);
        // Another one that is whole has no such line.
        p.set_data(vec![
            whole(),
            Notification {
                body: "short".into(),
                ..n(1, true)
            },
        ]);
        p.click(InboxHit::Row(1));
        assert!(body_y(&mut p, "short") < y);
    }

    /// What fetching a body clears is its own failure, never that of something else.
    #[test]
    fn a_fetched_body_leaves_other_failures() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data(vec![cut(2)]);
        p.click(InboxHit::Row(2));
        for done in [
            |p: &mut InboxPage| p.opened(n(2, true)),
            |p: &mut InboxPage| p.answered(&UiCommand::Open(2), Ok(())),
        ] {
            p.answered(&UiCommand::SetRead(vec![2], true), Err("pipe".into()));
            done(&mut p);
            assert!(p.failure.is_some());
            p.answered(&UiCommand::Open(2), Err("pipe".into()));
            done(&mut p);
            assert!(p.failure.is_none());
        }
    }

    /// The list grew and the open notification is now cut in it.
    #[test]
    fn an_open_notification_that_is_cut_later_is_fetched() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data(vec![n(2, true)]);
        p.click(InboxHit::Row(2));
        assert!(opens(&mut p).is_empty());
        p.set_data(vec![n(3, true), cut(2)]);
        assert_eq!(opens(&mut p), [2]);
    }

    /// Switching folders slides by their order (收件匣 → 未讀 → 封存: from the right; back:
    /// from the left); a notification in both folders moves to its place instead, and ones
    /// not in the new folder leave to the other side.
    #[test]
    fn folder_switch_slides_and_inserts() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let mut p = InboxPage::new(Lang::Zh, 0);
        // The inbox lists unread first: n3, n1, then n2 (read).
        p.set_data_at(vec![n(3, false), n(2, true), n(1, false)], t0);
        let rest = titles(&mut p, at(1));
        let x0 = rest["n3"].0;
        assert!(rest["n3"].1 < rest["n1"].1 && rest["n1"].1 < rest["n2"].1, "{rest:?}");
        // Inbox → Unread: n3 and n1 stay put, n2 leaves to the left, fading.
        p.click(InboxHit::Filter(Filter::Unread));
        p.set_data_at(vec![n(3, false), n(1, false)], at(1000));
        let s = titles(&mut p, at(1000));
        assert_eq!(s["n3"], rest["n3"], "in both, same place: still");
        assert_eq!(s["n1"], rest["n1"]);
        assert_eq!(s["n2"], rest["n2"], "the leaving one starts in place");
        let mid = titles(&mut p, at(1120));
        assert!(
            mid["n2"].0 < x0 && mid["n2"].2 < 1.0,
            "leaves left, fading: {:?}",
            mid["n2"]
        );
        assert_eq!(mid["n1"], rest["n1"]);
        let done = titles(&mut p, at(4000));
        assert!(!done.contains_key("n2"), "gone once it has left");
        // Unread → Inbox (back): the one coming back slides in from the left.
        p.click(InboxHit::Filter(Filter::Inbox));
        p.set_data_at(vec![n(3, false), n(2, true), n(1, false)], at(5000));
        let s = titles(&mut p, at(5016));
        assert!(s["n2"].0 < x0 - 100, "from the left: {:?}", s["n2"]);
        assert_eq!(s["n2"].1, rest["n2"].1, "into its own slot");
        assert!(p.animating(at(5016)) && !p.animating(at(9000)));
        // Inbox → Archived (nothing in common): all of it leaves left, the archive comes from
        // the right.
        p.click(InboxHit::Filter(Filter::Archived));
        p.set_data_at(vec![n(7, true)], at(10_000));
        let s = titles(&mut p, at(10_060));
        assert!(s["n3"].0 < x0 && s["n7"].0 > x0, "{s:?}");
        assert_eq!(titles(&mut p, at(14_000))["n7"], (x0, rest["n3"].1, 1.0));
    }

    #[test]
    fn bulk_actions_use_the_filters_and_confirm_deletes() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::Zh, 0);
        let now = std::time::Instant::now();
        p.level = Some(Severity::Warning);
        answer_list(&mut p, vec![n(5, false)]);
        p.commands.clear();
        let lay = p.layout(PANEL, 96, &m);
        let b = lay.read_all;
        assert_eq!(
            p.hit(b.x + 5, b.y + 5, PANEL, 96, &m),
            Some(InboxHit::MenuButton(Menu::Bulk))
        );
        // Archive: what the filters show.
        p.toggle_menu(Menu::Bulk, PANEL, 96, &m, now);
        p.click(InboxHit::MenuItem(1));
        assert!(matches!(
            p.commands.pop(),
            Some(UiCommand::ArchiveMatching(q)) if q.min_severity == Some(Severity::Warning)
        ));
        // Delete asks first; "cancel" (the first item, nearest the button) does nothing.
        p.toggle_menu(Menu::Bulk, PANEL, 96, &m, now);
        p.click(InboxHit::MenuItem(2));
        assert!(p.confirm_pending && p.commands.is_empty());
        p.confirm_pending = false;
        p.toggle_menu(Menu::ConfirmDelete, PANEL, 96, &m, now);
        p.click(InboxHit::MenuItem(0));
        assert!(p.commands.is_empty());
        p.toggle_menu(Menu::ConfirmDelete, PANEL, 96, &m, now);
        p.click(InboxHit::MenuItem(1));
        assert!(matches!(p.commands.pop(), Some(UiCommand::DeleteMatching(_))));
        // In the archive there is nothing to archive.
        p.filter = Filter::Archived;
        answer_list(&mut p, vec![]);
        assert_eq!(p.bulk_items().len(), 2);
    }

    /// Tor ui-design §6.4–6.5: 批次動作 is a menu button (28 high) whose actions open in a
    /// popup menu 4 px below it, left-aligned, not a drop-down over the button.
    #[test]
    fn bulk_actions_are_a_popup_menu() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::Zh, 0);
        let now = std::time::Instant::now();
        answer_list(&mut p, vec![]);
        let b = p.layout(PANEL, 96, &m).read_all;
        assert_eq!(b.h, 28);
        assert_eq!(b.w, widgets::menu_button_width("批次動作", 96, &m));
        for which in [Menu::Bulk, Menu::ConfirmDelete] {
            p.menu = None;
            p.toggle_menu(which, PANEL, 96, &m, now);
            let Some((_, fl)) = &p.menu else { panic!() };
            // Left-aligned with the button unless that would leave the window (8 px margin).
            let x = b.x.min(PANEL.right() - 8 - fl.rect().w);
            assert_eq!((fl.rect().x, fl.rect().y), (x, b.bottom() + 4), "{which:?}");
            assert!(fl.rect().w >= 140);
            assert_eq!(fl.selected, usize::MAX, "nothing is selected in an action menu");
        }
        // The value filters stay drop-downs: the selected row lies over the button.
        p.menu = None;
        p.toggle_menu(Menu::Level, PANEL, 96, &m, now);
        let Some((_, fl)) = &p.menu else { panic!() };
        let lb = p.layout(PANEL, 96, &m).level_btn;
        assert!(fl.rect().y < lb.y);
    }

    /// Tor ui-design §6.5: detail actions that do not fit go behind a ⋯ button (28 × 26)
    /// whose popup menu runs them; nothing is dropped.
    #[test]
    fn overflowing_actions_go_behind_more() {
        let m = ApproxMeasure { dpi: 96 };
        let now = std::time::Instant::now();
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.items = vec![n(7, false)];
        p.selected = Some(7);
        let narrow = Rect::new(195, 0, 560, 860);
        let lay = p.layout(narrow, 96, &m);
        let more = lay.more.expect("not everything fits");
        assert_eq!((more.w, more.h), (28, 26));
        assert!(lay.actions.len() < ACTIONS.len());
        assert_eq!(
            p.hit(more.x + 3, more.y + 3, narrow, 96, &m),
            Some(InboxHit::MenuButton(Menu::More))
        );
        p.toggle_menu(Menu::More, narrow, 96, &m, now);
        assert_eq!(p.overflow, ACTIONS[lay.actions.len()..].to_vec());
        p.commands.clear();
        let last = p.overflow.len() - 1;
        p.click(InboxHit::MenuItem(last));
        assert!(matches!(p.commands.last(), Some(UiCommand::Delete(ids)) if ids == &vec![7]));
        // Wide: no ⋯ at all.
        assert!(p.layout(PANEL, 96, &m).more.is_none());
    }

    #[test]
    fn filters_and_search_build_the_query() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.commands.clear();
        // The search box is in the title bar (above y = 0), placed by the control center.
        p.title_search = Some(Rect::new(450, -35, 240, 26));
        let now = std::time::Instant::now();
        let lay = p.layout(PANEL, 96, &m);
        // Source menu: the trigger opens it with "all" over the button; choosing acts.
        let b = lay.source_btn;
        assert_eq!(
            p.hit(b.x + 5, b.y + 5, PANEL, 96, &m),
            Some(InboxHit::MenuButton(Menu::Source))
        );
        p.toggle_menu(Menu::Source, PANEL, 96, &m, now);
        assert!(p.menu_open());
        let (_, fl) = p.menu.as_ref().unwrap();
        assert!(
            fl.rect().contains(b.x + 5, b.y + b.h / 2),
            "the selected item lies over the button"
        );
        // Everything outside the menu is inert while it is open.
        assert_eq!(p.hit(lay.refresh.x + 2, lay.refresh.y + 2, PANEL, 96, &m), None);
        let r = fl.rect();
        let syslog_y = r.y + 4 + 2 * 28 + 10;
        assert_eq!(p.hit(r.x + 10, syslog_y, PANEL, 96, &m), Some(InboxHit::MenuItem(2)));
        p.click(InboxHit::MenuItem(2));
        assert!(!p.menu_open());
        p.toggle_menu(Menu::Level, PANEL, 96, &m, now);
        p.click(InboxHit::MenuItem(3));
        // Escape closes an open menu without choosing.
        p.toggle_menu(Menu::Level, PANEL, 96, &m, now);
        p.key(&Key::Escape);
        assert!(!p.menu_open());
        assert_eq!(p.level, Some(Severity::Error));
        let lay = p.layout(PANEL, 96, &m);
        let (x, y) = (lay.search.x + 5, lay.search.y + 5);
        assert_eq!(p.hit(x, y, PANEL, 96, &m), Some(InboxHit::Search));
        assert!(p.pointer_down(Some(InboxHit::Search), x, y, PANEL, 96, &m));
        p.key(&Key::Paste("RAID".into()));
        let Some(UiCommand::Load(q)) = p.commands.last() else {
            panic!()
        };
        assert_eq!(q.sources, vec![Source::Syslog]);
        assert_eq!(q.min_severity, Some(Severity::Error));
        assert_eq!(q.text.as_deref(), Some("RAID"));
        assert_eq!(q.folder, Some(Folder::Inbox));
        // Escape clears the search, then leaves the box.
        p.key(&Key::Escape);
        assert_eq!(p.query().text, None);
        p.key(&Key::Escape);
        assert!(!p.search_focus);
        p.set_data(vec![]);
        let mut f = Frame::default();
        let t = Theme::new(true, Accent::default());
        p.paint(&mut f, PANEL, 96, &t, &m, None, None, Instant::now());
        let texts: Vec<String> = f
            .ops
            .iter()
            .filter_map(|o| match o {
                Op::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t == "沒有符合篩選條件的通知"), "{texts:?}");
    }

    #[test]
    fn scrollbar_drag_and_rows_clear_of_it() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data((1..=60).map(|i| n(i, true)).collect());
        let lay = p.layout(PANEL, 96, &m);
        assert!(lay.bar.needed());
        assert!(
            lay.rows.right() <= lay.bar.track.x - 2,
            "rows stop before the scrollbar"
        );
        let tr = lay.bar.track;
        let (x, y) = (tr.x + tr.w / 2, tr.bottom() - 5);
        assert_eq!(p.hit(x, y, PANEL, 96, &m), Some(InboxHit::Scrollbar));
        // Press low on the track: jumps down; dragging to the top returns to 0.
        p.pointer_down(Some(InboxHit::Scrollbar), x, y, PANEL, 96, &m);
        assert!(p.scroll > 0 && p.dragging());
        p.drag(x, tr.y - 100, PANEL, 96, &m);
        assert_eq!(p.scroll, 0);
        p.drag(x, tr.bottom() + 100, PANEL, 96, &m);
        assert_eq!(p.scroll, lay.bar.max());
        p.release();
        assert!(!p.dragging());
        // The last row is fully reachable.
        let last = lay.rows.y + 59 * lay.row_h - p.scroll;
        assert!(last + lay.row_h <= lay.rows.bottom() + 1);
    }

    #[test]
    fn civil_time() {
        // 2026-11-21 07:27 UTC = 15:27 in Taipei (+8).
        assert_eq!(full_time(1_795_246_020, 8 * 3600), "2026-11-21 15:27");
        assert_eq!(full_time(951_782_400, 0), "2000-02-29 00:00");
        assert_eq!(full_time(0, 0), "1970-01-01 00:00");
        assert_eq!(when(Lang::Zh, 100, 130, 0), "剛剛");
        assert_eq!(when(Lang::En, 0, 7200, 0), "2 h ago");
    }

    #[test]
    fn selecting_marks_read_and_actions_emit_commands() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::Zh, 0);
        assert!(matches!(p.commands.drain(..).next(), Some(UiCommand::Load(_))));
        p.set_data(vec![n(5, false), n(4, true)]);
        let lay = p.layout(PANEL, 96, &m);
        let row0 = (lay.list.x + 20, lay.list.y + 10);
        assert_eq!(p.hit(row0.0, row0.1, PANEL, 96, &m), Some(InboxHit::Row(5)));
        p.click(InboxHit::Row(5));
        assert_eq!(p.commands, vec![UiCommand::SetRead(vec![5], true)]);
        p.commands.clear();
        let lay = p.layout(PANEL, 96, &m);
        let (a, r) = lay.actions[0];
        assert_eq!(a, Action::ToggleRead);
        assert_eq!(
            p.hit(r.x + 2, r.y + 2, PANEL, 96, &m),
            Some(InboxHit::Action(Action::ToggleRead))
        );
        p.click(InboxHit::Action(Action::ToggleRead));
        assert_eq!(p.commands, vec![UiCommand::SetRead(vec![5], false)]);
        p.click(InboxHit::Action(Action::Delete));
        assert_eq!(p.commands.last(), Some(&UiCommand::Delete(vec![5])));
        assert!(p.selected.is_none());
    }

    /// Opening an unread notification marks it read but does not take it off the list: in
    /// "Unread" it stays (shown as read) until the list is refreshed or the folder changes.
    #[test]
    fn opened_unread_stays_until_refresh() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.click(InboxHit::Filter(Filter::Unread));
        p.commands.clear();
        p.set_data(vec![n(5, false), n(4, false)]);
        p.click(InboxHit::Row(5));
        // The service's answer after marking it read: 5 is no longer unread.
        p.set_data(vec![n(4, false)]);
        let ids: Vec<i64> = p.items.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![5, 4]);
        assert!(p.items[0].read);
        assert_eq!(p.selected, Some(5));
        // Marked unread again and back from the service: listed once.
        p.set_data(vec![n(5, false), n(4, false)]);
        assert_eq!(p.items.iter().filter(|n| n.id == 5).count(), 1);
        p.set_data(vec![n(4, false)]);
        // Deleting or archiving it does take it away.
        p.click(InboxHit::Action(Action::Delete));
        p.answered(&UiCommand::Delete(vec![5]), Ok(()));
        p.set_data(vec![n(4, false)]);
        assert_eq!(p.items.iter().map(|n| n.id).collect::<Vec<_>>(), vec![4]);
        // Refresh: only what is unread now.
        p.click(InboxHit::Row(4));
        p.click(InboxHit::Refresh);
        p.set_data(vec![]);
        assert!(p.items.is_empty());
    }

    /// The inbox asks for unread ones first, and one just opened keeps its place.
    #[test]
    fn inbox_lists_unread_first() {
        assert!(Filter::Inbox.query().unread_first);
        assert!(Filter::Unread.query().unread_first);
        assert!(!Filter::Archived.query().unread_first);
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data(vec![n(4, false), n(9, true), n(2, true)]);
        p.click(InboxHit::Row(4));
        // Read now, the service lists it after the newer read one.
        p.set_data(vec![n(9, true), n(4, true), n(2, true)]);
        assert_eq!(p.items.iter().map(|n| n.id).collect::<Vec<_>>(), vec![4, 9, 2]);
    }

    #[test]
    fn filter_switch_reloads_and_paints() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::En, 0);
        p.commands.clear();
        p.click(InboxHit::Filter(Filter::Archived));
        assert!(matches!(&p.commands[0], UiCommand::Load(q) if q.folder == Some(Folder::Archived)));
        let theme = Theme::new(true, Accent::default());
        let mut f = Frame::default();
        p.paint(&mut f, PANEL, 96, &theme, &m, None, None, Instant::now());
        assert!(f.ops.iter().any(|o| matches!(o, Op::Text(t) if t.text == "Loading…")));
        p.set_data((0..100).map(|i| n(i, true)).collect());
        assert!(p.wheel(-120, PANEL.x + 60, 300, PANEL, 96, &m));
        let mut f = Frame::default();
        p.paint(&mut f, PANEL, 96, &theme, &m, None, None, Instant::now());
        assert!(f
            .ops
            .iter()
            .any(|o| matches!(o, Op::Text(t) if t.text.contains("SMTP · 192.168.137.92  Disk 3 SMART warning"))));
    }

    fn texts(p: &mut InboxPage, dpi: u32) -> Vec<(Rect, String)> {
        let m = ApproxMeasure { dpi };
        let theme = Theme::new(true, Accent::default());
        let mut f = Frame::default();
        p.paint(&mut f, PANEL, dpi, &theme, &m, None, None, Instant::now());
        f.ops
            .iter()
            .filter_map(|o| match o {
                Op::Text(t) => Some((t.rect, t.text.clone())),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn message(p: &mut InboxPage) -> Option<String> {
        texts(p, 96)
            .into_iter()
            .map(|t| t.1)
            .find(|t| t.contains("操作失敗") || t.contains("failed") || t.contains("失敗しました"))
    }

    fn ids(p: &InboxPage) -> Vec<(i64, bool)> {
        p.items.iter().map(|n| (n.id, n.read)).collect()
    }

    /// Every request that fails says why, in the page's language, and leaves the list as it
    /// was; the list that follows the failure does not take the message away.
    #[test]
    fn a_failed_operation_is_shown_and_the_list_stays() {
        let q = Query::default;
        for c in [
            UiCommand::SetRead(vec![5], false),
            UiCommand::SetPinned(vec![5], true),
            UiCommand::Archive(vec![5]),
            UiCommand::Unarchive(vec![5]),
            UiCommand::Delete(vec![5]),
            UiCommand::ArchiveMatching(q()),
            UiCommand::DeleteMatching(q()),
            UiCommand::MarkAllRead,
        ] {
            for (l, want) in [
                (Lang::Zh, "操作失敗：pipe"),
                (Lang::En, "The operation failed: pipe"),
                (Lang::Ja, "操作に失敗しました：pipe"),
            ] {
                let mut p = InboxPage::new(l, 0);
                p.set_data(vec![n(5, false), n(4, true)]);
                assert_eq!(message(&mut p), None);
                p.answered(&c, Err("pi\u{202E}pe".into()));
                assert_eq!(message(&mut p).as_deref(), Some(want), "{c:?}");
                assert_eq!(ids(&p), [(5, false), (4, true)]);
                p.set_data(vec![n(5, false), n(4, true)]);
                assert_eq!(message(&mut p).as_deref(), Some(want), "{c:?}");
            }
        }
    }

    /// The message goes with the next success of this page or with "refresh".
    #[test]
    fn a_failure_goes_with_the_next_success() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.set_data(vec![n(5, false)]);
        let load = UiCommand::Load(p.query());
        for ok in [UiCommand::SetPinned(vec![5], true), load.clone()] {
            p.answered(&UiCommand::Delete(vec![5]), Err("pipe".into()));
            assert!(message(&mut p).is_some());
            p.answered(&ok, Ok(()));
            assert_eq!(message(&mut p), None);
        }
        p.answered(&UiCommand::Delete(vec![5]), Err("pipe".into()));
        p.click(InboxHit::Refresh);
        assert_eq!(message(&mut p), None);
        // A list that could not be read: any later list makes up for it.
        p.answered(&load, Err("pipe".into()));
        assert_eq!(message(&mut p).as_deref(), Some("操作失敗：pipe"));
        assert_eq!(ids(&p), [(5, false)]);
        p.set_data(vec![n(5, false)]);
        assert_eq!(message(&mut p), None);
    }

    /// The very first list fails: the reason, not "loading" for ever.
    #[test]
    fn a_failed_first_list_is_not_loading() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        assert!(texts(&mut p, 96).iter().any(|t| t.1 == "載入中…"));
        p.answered(&UiCommand::Load(p.query()), Err("pipe".into()));
        let t = texts(&mut p, 96);
        assert!(t.iter().any(|t| t.1 == "操作失敗：pipe"), "{t:?}");
        assert!(!t.iter().any(|t| t.1 == "載入中…" || t.1 == "沒有通知"), "{t:?}");
        p.click(InboxHit::Refresh);
        assert!(texts(&mut p, 96).iter().any(|t| t.1 == "載入中…"));
    }

    /// What a click already changed here goes back when the service did not do it.
    #[test]
    fn a_failed_operation_undoes_what_the_click_showed() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        p.click(InboxHit::Filter(Filter::Unread));
        p.set_data(vec![n(5, false), n(4, false)]);
        p.click(InboxHit::Row(5));
        assert_eq!(ids(&p), [(5, true), (4, false)]);
        p.answered(&UiCommand::SetRead(vec![5], true), Err("pipe".into()));
        assert_eq!(ids(&p), [(5, false), (4, false)]);
        p.set_data(vec![n(4, false)]);
        assert_eq!(ids(&p), [(4, false)], "nothing is kept for it");
        // One opened here and kept: a delete that fails does not take it off the list, a
        // delete that succeeds does.
        p.click(InboxHit::Row(4));
        p.answered(&UiCommand::SetRead(vec![4], true), Ok(()));
        p.set_data(vec![]);
        for c in [
            UiCommand::Delete(vec![4]),
            UiCommand::Archive(vec![4]),
            UiCommand::SetRead(vec![4], false),
        ] {
            p.selected = Some(4);
            p.click(InboxHit::Action(match c {
                UiCommand::Delete(_) => Action::Delete,
                UiCommand::Archive(_) => Action::ToggleArchive,
                _ => Action::ToggleRead,
            }));
            assert_eq!(p.commands.last(), Some(&c));
            p.answered(&c, Err("pipe".into()));
            p.set_data(vec![]);
            assert_eq!(ids(&p), [(4, true)], "{c:?}");
        }
        p.answered(&UiCommand::Delete(vec![4]), Ok(()));
        p.set_data(vec![]);
        assert_eq!(ids(&p), []);
    }

    /// Any reason stays between the bar and the list, inside the page, and clicks still meet
    /// the rows where they are drawn.
    #[test]
    fn a_long_reason_wraps_above_the_list() {
        for dpi in [96, 144, 192] {
            let m = ApproxMeasure { dpi };
            for why in ["x".to_string(), "長".repeat(5000), "w".repeat(5000)] {
                let mut p = InboxPage::new(Lang::Zh, 0);
                p.set_data(vec![n(5, true)]);
                let before = p.layout(PANEL, dpi, &m);
                p.answered(&UiCommand::MarkAllRead, Err(why));
                let lay = p.layout(PANEL, dpi, &m);
                let (r, _) = texts(&mut p, dpi)
                    .into_iter()
                    .find(|t| t.1.starts_with("操作失敗"))
                    .unwrap();
                assert!(r.y >= before.refresh.bottom() && r.bottom() <= lay.list.y);
                assert!(r.x >= PANEL.x && r.right() <= PANEL.right());
                assert!(lay.list.y > before.list.y);
                let at = (lay.rows.x + 20, lay.rows.y + 10);
                assert_eq!(p.hit(at.0, at.1, PANEL, dpi, &m), Some(InboxHit::Row(5)));
            }
        }
    }

    /// No list yet, and then another operation fails too: still not "loading".
    #[test]
    fn a_later_failure_does_not_bring_loading_back() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        let load = UiCommand::Load(p.query());
        p.answered(&load, Err("pipe".into()));
        p.answered(&UiCommand::MarkAllRead, Err("again".into()));
        let t = texts(&mut p, 96);
        assert!(t.iter().any(|t| t.1 == "操作失敗：again"), "{t:?}");
        assert!(!t.iter().any(|t| t.1 == "載入中…" || t.1 == "沒有通知"), "{t:?}");
        // The list arrives: that failure is still the last one, and the list is known.
        p.set_data(vec![]);
        let t = texts(&mut p, 96);
        assert!(t.iter().any(|t| t.1 == "操作失敗：again") && t.iter().any(|t| t.1 == "沒有通知"));
        // Another folder: loading, until that fails as well.
        p.click(InboxHit::Filter(Filter::Archived));
        assert!(texts(&mut p, 96).iter().any(|t| t.1 == "載入中…"));
        p.answered(&load, Err("pipe".into()));
        assert!(!texts(&mut p, 96).iter().any(|t| t.1 == "載入中…"));
    }

    /// The service answers the page's last `Load` with `items`.
    fn answer_list(p: &mut InboxPage, items: Vec<Notification>) {
        let load = UiCommand::Load(p.query());
        p.set_data(items);
        p.answered(&load, Ok(()));
    }

    /// Chooses item `i` of the bulk menu; the commands it sent, and whether it asks first.
    fn bulk(p: &mut InboxPage, i: usize) -> (Vec<UiCommand>, bool) {
        let m = ApproxMeasure { dpi: 96 };
        p.commands.clear();
        p.menu = None;
        p.toggle_menu(Menu::Bulk, PANEL, 96, &m, Instant::now());
        p.click(InboxHit::MenuItem(i));
        (std::mem::take(&mut p.commands), std::mem::take(&mut p.confirm_pending))
    }

    /// Opens the bulk menu: the texts of its items.
    fn open_bulk(p: &mut InboxPage) -> Vec<String> {
        let m = ApproxMeasure { dpi: 96 };
        p.menu = None;
        p.toggle_menu(Menu::Bulk, PANEL, 96, &m, Instant::now());
        p.menu.as_ref().expect("the bulk menu").1.items.clone()
    }

    fn assert_bulk(p: &mut InboxPage, available: bool, what: &str) {
        let archive = available && p.filter != Filter::Archived;
        let mut want = vec!["全部標為已讀"];
        if archive {
            want.push("封存篩選結果");
        }
        if available {
            want.push("刪除篩選結果…");
        }
        assert_eq!(open_bulk(p), want, "{what}");
        assert_eq!(bulk(p, 0), (vec![UiCommand::MarkAllRead], false), "{what}");
        if archive {
            let sent = vec![UiCommand::ArchiveMatching(p.query())];
            assert_eq!(bulk(p, 1), (sent, false), "{what}");
        }
        if available {
            assert_eq!(bulk(p, want.len() - 1), (vec![], true), "{what}");
        }
    }

    /// The items act as they were shown, or not at all, whatever changes while the menu is
    /// open: its folder, its list, or whether that list is known.
    #[test]
    fn an_open_bulk_menu_keeps_its_items() {
        type Change = fn(&mut InboxPage);
        let listed = |p: &mut InboxPage| answer_list(p, vec![n(5, false)]);
        let to_unread = |p: &mut InboxPage| p.click(InboxHit::Filter(Filter::Unread));
        // Opened with every item; then the list is unknown, or another choice's.
        let changes: [Change; 3] = [
            |p| p.click(InboxHit::Filter(Filter::Unread)),
            |p| {
                p.click(InboxHit::Filter(Filter::Unread));
                answer_list(p, vec![n(5, false)]);
            },
            |p| {
                p.click(InboxHit::Filter(Filter::Archived));
                answer_list(p, vec![n(1, true)]);
            },
        ];
        for (c, change) in changes.into_iter().enumerate() {
            for i in 0..3 {
                let mut p = InboxPage::new(Lang::Zh, 0);
                listed(&mut p);
                assert_eq!(open_bulk(&mut p).len(), 3);
                change(&mut p);
                p.commands.clear();
                p.click(InboxHit::MenuItem(i));
                let sent = if i == 0 { vec![UiCommand::MarkAllRead] } else { vec![] };
                assert_eq!(p.commands, sent, "change {c}, item {i}");
                assert!(!p.confirm_pending, "change {c}, item {i}");
            }
        }
        // The same choice's list again: nothing changed for the items.
        let mut p = InboxPage::new(Lang::Zh, 0);
        listed(&mut p);
        open_bulk(&mut p);
        p.set_data(vec![n(5, false), n(6, false)]);
        p.commands.clear();
        p.click(InboxHit::MenuItem(1));
        assert_eq!(p.commands, [UiCommand::ArchiveMatching(p.query())]);
        // Opened with one item; then the list arrives.
        for i in 0..3 {
            let mut p = InboxPage::new(Lang::Zh, 0);
            listed(&mut p);
            to_unread(&mut p);
            assert_eq!(open_bulk(&mut p).len(), 1);
            listed(&mut p);
            p.commands.clear();
            p.click(InboxHit::MenuItem(i));
            let sent = if i == 0 { vec![UiCommand::MarkAllRead] } else { vec![] };
            assert_eq!(p.commands, sent, "item {i}");
            assert!(!p.confirm_pending, "item {i}");
        }
    }

    /// Every way to change what is listed. "Archive / delete what is shown" wait for the list
    /// of the new choice, also when it cannot be read; "mark all read" does not depend on it.
    #[test]
    fn bulk_actions_wait_for_the_list_of_the_filters() {
        type Change = fn(&mut InboxPage);
        let pick = |p: &mut InboxPage, which, i| {
            let m = ApproxMeasure { dpi: 96 };
            p.toggle_menu(which, PANEL, 96, &m, Instant::now());
            p.click(InboxHit::MenuItem(i));
        };
        let changes: [(&str, Change); 6] = [
            ("unread", |p| p.click(InboxHit::Filter(Filter::Unread))),
            ("archived", |p| p.click(InboxHit::Filter(Filter::Archived))),
            ("source", |_| {}),
            ("level", |_| {}),
            ("search", |p| {
                p.search_focus = true;
                p.key(&Key::Char('R'));
            }),
            ("search cleared", |p| {
                p.search_focus = true;
                p.key(&Key::Escape);
            }),
        ];
        for (what, change) in changes {
            let mut p = InboxPage::new(Lang::Zh, 0);
            if what == "search cleared" {
                p.search.set_text("RAID");
            }
            assert_bulk(&mut p, false, "no list yet");
            answer_list(&mut p, vec![n(5, false)]);
            assert_bulk(&mut p, true, what);
            let old = p.query();
            match what {
                "source" => pick(&mut p, Menu::Source, 1),
                "level" => pick(&mut p, Menu::Level, 2),
                _ => change(&mut p),
            }
            let load = UiCommand::Load(p.query());
            assert_ne!(old, p.query(), "{what}");
            assert_eq!(p.commands.last(), Some(&load), "{what}");
            assert_bulk(&mut p, false, what);
            // A push of the service still lists the old choice.
            p.set_data(vec![n(5, false), n(6, false)]);
            assert_bulk(&mut p, false, what);
            // The new list cannot be read, nor by another try.
            p.answered(&load, Err("pipe".into()));
            assert_bulk(&mut p, false, what);
            p.click(InboxHit::Refresh);
            p.answered(&load, Err("pipe".into()));
            assert_bulk(&mut p, false, what);
            // Read: available again.
            p.click(InboxHit::Refresh);
            answer_list(&mut p, vec![n(7, false)]);
            assert_bulk(&mut p, true, what);
            // And after pushes and a refresh that fails: the list is still this choice's.
            p.set_data(vec![n(7, false), n(8, false)]);
            assert_bulk(&mut p, true, what);
            p.click(InboxHit::Refresh);
            p.answered(&load, Err("pipe".into()));
            assert_bulk(&mut p, true, what);
        }
    }

    /// The list could not be read, but one a push of the service brought is the new choice's.
    #[test]
    fn a_pushed_list_makes_up_for_a_failed_one() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        answer_list(&mut p, vec![n(5, false)]);
        p.click(InboxHit::Filter(Filter::Unread));
        p.answered(&UiCommand::Load(p.query()), Err("pipe".into()));
        assert_bulk(&mut p, false, "failed");
        p.set_data(vec![n(5, false)]);
        assert_bulk(&mut p, true, "pushed");
    }

    /// Another folder and back before anything was answered: the old list is on screen, and
    /// the actions still wait for the one asked for last.
    #[test]
    fn going_back_waits_for_the_list_too() {
        let mut p = InboxPage::new(Lang::Zh, 0);
        answer_list(&mut p, vec![n(5, false)]);
        p.click(InboxHit::Filter(Filter::Unread));
        let between = UiCommand::Load(p.query());
        p.click(InboxHit::Filter(Filter::Inbox));
        assert_bulk(&mut p, false, "back");
        // The list of the folder in between, before and after its answer.
        p.set_data(vec![n(6, false)]);
        assert_bulk(&mut p, false, "the other folder's list");
        p.answered(&between, Ok(()));
        assert_bulk(&mut p, false, "the other folder's answer");
        answer_list(&mut p, vec![n(5, false)]);
        assert_bulk(&mut p, true, "answered");
    }

    /// Lists carry no query. Whatever the order of answers, pushes and failures (also with
    /// the event queue dropping superseded lists, and read half-way), the bulk actions are
    /// only available while the rows shown are the current choice's, and are in the end.
    #[test]
    fn bulk_actions_match_the_rows_in_any_order_of_events() {
        use std::collections::VecDeque;
        // Which choice a query belongs to: its rows are the notification with that id.
        let row = |q: &Query| match (q.folder, q.unread_only) {
            (Some(Folder::Archived), _) => 3,
            (_, true) => 2,
            _ => 1,
        };
        // As `link::queue_event`: only the newest list stays queued (`Ok`).
        type Event = Result<i64, (UiCommand, Result<(), String>)>;
        fn publish(events: &mut Vec<Event>, e: Event) {
            if e.is_ok() {
                events.retain(|x| x.is_err());
            }
            events.push(e);
        }
        let mut available = 0;
        for seed in 1..=800u64 {
            let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut below = |k: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 16) % k
            };
            // Commands overtake each other in half of the runs (`link::commands` puts one it
            // looked at back at the end).
            let overtake = seed % 2 == 0;
            let mut p = InboxPage::new(Lang::Zh, 0);
            let mut queue: VecDeque<Option<UiCommand>> = VecDeque::new();
            let mut events: Vec<Event> = Vec::new();
            let mut link: Option<Query> = None;
            // Also with a `Load` the page did not send itself, and an answer to one that was
            // not sent (the list after another request failed). From then on a list may be
            // taken for the current one until the next event, the answer right behind it.
            let uncounted = seed % 4 < 2;
            let mut miscounted = false;
            for step in 0..80 {
                let ending = step >= 60;
                match if ending { 9 } else { below(10) } {
                    0 | 1 => p.click(InboxHit::Filter(FILTERS[below(3) as usize])),
                    2 => p.click(InboxHit::Refresh),
                    // The page is opened again (`ControlCenter::go`).
                    3 if uncounted => {
                        p.commands.push(UiCommand::Load(p.query()));
                        miscounted = true;
                    }
                    4 => p.commands.push(UiCommand::SetPinned(vec![1], true)),
                    5 => queue.push_back(None),
                    _ => {}
                }
                if step == 60 {
                    p.click(InboxHit::Refresh);
                }
                queue.extend(p.commands.drain(..).map(Some));
                if overtake && !ending && queue.len() > 1 && below(3) == 0 {
                    queue.rotate_left(1);
                }
                let mut told: VecDeque<Event> = VecDeque::new();
                for _ in 0..if ending { 9 } else { below(3) } {
                    let Some(cmd) = queue.pop_front() else { break };
                    if let Some(UiCommand::Load(q)) = &cmd {
                        link = Some(q.clone());
                    }
                    let Some(q) = link.clone() else { continue };
                    let load = UiCommand::Load(q.clone());
                    let counted = uncounted || !matches!(cmd, Some(UiCommand::SetPinned(..)));
                    let failed = !ending && counted && below(4) == 0;
                    if let Some(c @ UiCommand::SetPinned(..)) = &cmd {
                        told.push_back(Err((c.clone(), Ok(()))));
                        miscounted |= failed;
                    }
                    if !failed {
                        told.push_back(Ok(row(&q)));
                    }
                    if cmd == Some(load.clone()) || (failed && cmd.is_some()) {
                        let r = if failed { Err("pipe".into()) } else { Ok(()) };
                        told.push_back(Err((load, r)));
                    }
                }
                loop {
                    // The window reads the queue at any moment, all of it at once.
                    for _ in 0..1 + below(3) {
                        if let Some(e) = told.pop_front() {
                            publish(&mut events, e);
                        }
                    }
                    for e in events.drain(..) {
                        match e {
                            Ok(id) => p.set_data(vec![n(id, false)]),
                            Err((c, r)) => p.answered(&c, r),
                        }
                    }
                    let delete = p.bulk_items().len() - 1;
                    let answer_next = matches!(told.front(), Some(Err((UiCommand::Load(_), _))));
                    if bulk(&mut p, delete).1 && !(miscounted && answer_next) {
                        available += 1;
                        assert_eq!(p.items[0].id, row(&p.query()), "seed {seed}, step {step}");
                    }
                    if told.is_empty() {
                        break;
                    }
                }
            }
            assert_bulk(&mut p, true, &format!("seed {seed}: everything answered"));
        }
        assert!(available > 5_000, "{available}");
    }

    /// The confirmation deletes what it was opened for, whatever changes while it is open.
    #[test]
    fn a_confirmed_delete_keeps_the_query_it_asked_about() {
        type Change = fn(&mut InboxPage);
        let changes: [(&str, Change); 5] = [
            ("nothing", |_| {}),
            ("folder", |p| p.click(InboxHit::Filter(Filter::Archived))),
            ("folder and its list", |p| {
                p.click(InboxHit::Filter(Filter::Archived));
                answer_list(p, vec![n(1, true), n(2, true)]);
            }),
            ("search", |p| {
                p.search_focus = true;
                p.key(&Key::Char('R'));
            }),
            ("pushed list", |p| p.set_data(vec![n(5, false), n(6, false)])),
        ];
        let m = ApproxMeasure { dpi: 96 };
        for (what, change) in changes {
            let mut p = InboxPage::new(Lang::Zh, 0);
            answer_list(&mut p, vec![n(5, false)]);
            let asked = p.query();
            assert_eq!(bulk(&mut p, 2), (vec![], true));
            p.toggle_menu(Menu::ConfirmDelete, PANEL, 96, &m, Instant::now());
            let (_, fl) = p.menu.as_ref().expect("the confirmation");
            assert_eq!(fl.items[1], "確認刪除（1 則，釘選的保留）");
            change(&mut p);
            p.commands.clear();
            p.click(InboxHit::MenuItem(1));
            assert_eq!(p.commands, [UiCommand::DeleteMatching(asked)], "{what}");
        }
    }

    /// No confirmation about a list that is not the current choice's; an earlier one's query
    /// is not used again.
    #[test]
    fn no_confirmation_without_the_list_of_the_filters() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::Zh, 0);
        answer_list(&mut p, vec![n(5, false)]);
        p.toggle_menu(Menu::ConfirmDelete, PANEL, 96, &m, Instant::now());
        p.click(InboxHit::MenuItem(0));
        p.click(InboxHit::Filter(Filter::Unread));
        p.commands.clear();
        p.toggle_menu(Menu::ConfirmDelete, PANEL, 96, &m, Instant::now());
        assert!(!p.menu_open());
        p.click(InboxHit::MenuItem(1));
        assert_eq!(p.commands, []);
    }

    /// The line of a failure slides in and out between the bar and the list: the list gives
    /// way by as much, rows are clicked where they are, and the scroll stays inside it.
    #[test]
    fn a_failure_slides_in_and_out() {
        use std::time::Duration;
        crate::form::ANIMATIONS.with(|a| a.set(true));
        let t0 = Instant::now();
        let refused = UiCommand::SetPinned(vec![5], true);
        let why = || Err("zzz ".repeat(75));
        for dpi in [96, 144, 192] {
            let m = ApproxMeasure { dpi };
            let panel = Rect::new(scale(195, dpi), 0, scale(945, dpi), scale(700, dpi));
            let mut p = InboxPage::new(Lang::Zh, 0);
            let set = |p: &mut InboxPage, ms: u64| p.clock = Some(t0 + Duration::from_millis(ms));
            set(&mut p, 0);
            p.set_data_at((1..=40).rev().map(|i| n(i, true)).collect(), t0);
            // Paints; the opacity of the message and the top of the first row's title.
            let paint = |p: &mut InboxPage| -> (Option<f32>, Option<i32>) {
                let t = Theme::new(true, Accent::default());
                let mut f = Frame::default();
                let now = p.now();
                p.paint(&mut f, panel, dpi, &t, &m, None, None, now);
                let text = |what: &str| {
                    f.ops.iter().find_map(|o| match o {
                        Op::Text(x) if x.text.contains(what) => Some((x.alpha, x.rect.y)),
                        _ => None,
                    })
                };
                (text("zzz").map(|x| x.0), text("n40").map(|x| x.1))
            };
            // The top of the list; everything below the line is under what is seen of it.
            let list = |p: &InboxPage| -> i32 {
                let lay = p.layout(panel, dpi, &m);
                assert_eq!(lay.list.bottom(), panel.bottom() - scale(m::CONTENT_LEFT_PAD, dpi));
                assert_eq!((lay.detail.y, lay.detail.h), (lay.list.y, lay.list.h));
                if let Some(msg) = &lay.message {
                    assert!(msg.clip.y >= lay.refresh.bottom() && msg.clip.bottom() < lay.list.y);
                    assert!(msg.clip.right() <= panel.right());
                }
                lay.list.y
            };
            let one_way = |p: &mut InboxPage, from: u64| -> (i32, i32) {
                let mut tops = Vec::new();
                for i in 0..=22 {
                    set(p, from + i * 10);
                    let row = paint(p).1.unwrap();
                    let lay = p.layout(panel, dpi, &m);
                    assert_eq!(row, lay.rows.y + scale(10, dpi), "painted with the list");
                    // The first row from its first line on, the second right below it.
                    let x = lay.rows.x + 5;
                    let hit = |y| p.hit(x, y, panel, dpi, &m);
                    assert_eq!(hit(lay.rows.y), Some(InboxHit::Row(40)));
                    assert_eq!(hit(lay.rows.y + lay.row_h), Some(InboxHit::Row(39)));
                    assert_eq!(hit(lay.list.y - 1), None);
                    tops.push(list(p));
                }
                let (a, b) = (tops[0], tops[22]);
                assert_ne!(a, b, "it moves");
                for w in tops.windows(2) {
                    let step = (w[1] - w[0]) * (b - a).signum();
                    assert!((0..=(b - a).abs() * 14 / 100 + 3).contains(&step), "{w:?}");
                }
                (a, b)
            };
            assert_eq!(paint(&mut p).0, None);
            let before = list(&p);
            p.answered(&refused, why());
            assert_eq!((list(&p), paint(&mut p).0), (before, Some(0.0)), "no jump at the start");
            assert!(p.animating(p.now()));
            let (from, there) = one_way(&mut p, 0);
            assert_eq!(from, before);
            set(&mut p, 80);
            let a = paint(&mut p).0.unwrap();
            assert!(a > 0.0 && a < 1.0, "{a}");
            set(&mut p, 1000);
            assert_eq!((paint(&mut p).0, p.animating(p.now())), (Some(1.0), false));
            // Another operation fails: no replay.
            p.answered(&refused, why());
            assert_eq!((list(&p), p.animating(p.now())), (there, false));

            // Out, scrolled to the end: the list grows and the last row stays at its bottom.
            p.wheel(-120_000, panel.x + scale(60, dpi), there + 50, panel, dpi, &m);
            let end = p.scroll;
            assert_eq!(end, p.layout(panel, dpi, &m).bar.max());
            p.answered(&refused, Ok(()));
            assert!(p.animating(p.now()));
            for ms in (1000..=1220).step_by(20) {
                set(&mut p, ms);
                paint(&mut p);
                assert_eq!(p.scroll, p.layout(panel, dpi, &m).bar.max());
            }
            assert_eq!(p.scroll, end - (there - before));
            assert_eq!((paint(&mut p).0, p.animating(p.now())), (None, false));
            p.scroll = 0;

            // In again, and the other way half way through: on from there.
            set(&mut p, 2000);
            p.answered(&refused, why());
            set(&mut p, 2110);
            let half = list(&p);
            assert!(before < half && half < there);
            p.answered(&refused, Ok(()));
            assert_eq!(list(&p), half);
            // "Refresh" takes it away and fails at once: hardly a step, and back.
            set(&mut p, 3000);
            p.answered(&refused, why());
            set(&mut p, 4000);
            p.click(InboxHit::Refresh);
            assert_eq!(list(&p), there);
            assert_eq!(one_way(&mut p, 4000), (there, before));
            set(&mut p, 4010);
            let near = list(&p);
            p.answered(&UiCommand::Load(p.query()), why());
            assert_eq!(list(&p), near);
            assert!(there - near <= scale(1, dpi));
            // The list that arrives makes up for it.
            set(&mut p, 5000);
            p.set_data_at((1..=40).rev().map(|i| n(i, true)).collect(), p.now());
            assert_eq!(one_way(&mut p, 5000), (there, before));

            // It failed while the page was not shown: there when the page opens.
            p.answered(&refused, why());
            set(&mut p, 9000);
            assert_eq!((paint(&mut p).0, p.animating(p.now())), (Some(1.0), false));
            // Without the system's animations: gone and there at once.
            crate::form::ANIMATIONS.with(|a| a.set(false));
            p.answered(&refused, Ok(()));
            assert_eq!((paint(&mut p).0, list(&p)), (None, before));
            p.answered(&refused, why());
            assert_eq!((paint(&mut p).0, list(&p)), (Some(1.0), there));
            assert!(!p.animating(p.now()));
            crate::form::ANIMATIONS.with(|a| a.set(true));
        }
    }
}
