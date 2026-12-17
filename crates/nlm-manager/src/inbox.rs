//! Notification center page: filters, list, detail pane and actions. Platform-neutral; the
//! data arrives through [`InboxPage::set_data`] and actions leave as [`UiCommand`]s.

use crate::bridge::UiCommand;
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
}

/// A change of the listed notifications, animating (docs/ui-design.zh-TW.md §8): rows in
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

pub struct InboxPage {
    lang: Lang,
    filter: Filter,
    items: Vec<Notification>,
    loaded: bool,
    selected: Option<i64>,
    /// Opened here while unread (so read now): listed in their place, also under "Unread",
    /// until the list is refreshed or the folder or filters change.
    kept: Vec<Notification>,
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
    /// The bulk delete was chosen: the control center opens its confirmation next.
    pub confirm_pending: bool,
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
            confirm_pending: false,
            grab: None,
            utc_offset,
            motion: None,
            next_dir: 0,
            shown: false,
            commands: vec![UiCommand::Load(Filter::Inbox.query())],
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

    /// The bulk menu's items for the current folder.
    fn bulk_items(&self) -> Vec<(Bulk, String)> {
        let l = self.lang;
        let mut v = vec![(Bulk::ReadAll, tr(l, "全部標為已讀", "Mark all read").to_string())];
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
        self.commands.push(UiCommand::Load(self.query()));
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
                let items = self
                    .bulk_items()
                    .into_iter()
                    .map(|(b, t)| (b.glyph(), t))
                    .collect::<Vec<_>>();
                let sep = items.len() - 1;
                let fl = Flyout::popup(lay.read_all, icons(items), vec![sep], bounds, dpi, measure, now);
                self.menu = Some((which, fl));
                return;
            }
            Menu::ConfirmDelete => {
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
    fn dragging(&self) -> bool {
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
        self.loaded = true;
        if self.selected.is_some_and(|id| !self.items.iter().any(|n| n.id == id)) {
            self.selected = None;
        }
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
        let top = bar_y + bar_h + s(m::CARD_GAP);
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
                        Menu::Bulk => match self.bulk_items().get(i).map(|b| b.0) {
                            Some(Bulk::ReadAll) => self.commands.push(UiCommand::MarkAllRead),
                            Some(Bulk::Archive) => {
                                self.commands.push(UiCommand::ArchiveMatching(self.query()));
                                self.selected = None;
                            }
                            Some(Bulk::Delete) => self.confirm_pending = true,
                            None => {}
                        },
                        Menu::More => {
                            if let Some(a) = self.overflow.get(i).copied() {
                                self.click(InboxHit::Action(a));
                            }
                        }
                        Menu::ConfirmDelete => {
                            if i == 1 {
                                self.commands.push(UiCommand::DeleteMatching(self.query()));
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
                self.commands.push(UiCommand::Load(self.query()));
            }
            InboxHit::Row(id) => {
                self.selected = Some(id);
                // Opening an unread notification marks it read, like a mail client.
                if let Some(n) = self.items.iter_mut().find(|n| n.id == id) {
                    if !n.read {
                        n.read = true;
                        let opened = n.clone();
                        self.keep(opened);
                        self.commands.push(UiCommand::SetRead(vec![id], true));
                    }
                }
            }
            InboxHit::Action(a) => {
                let Some(n) = self.selected_item().cloned() else { return };
                let ids = vec![n.id];
                match a {
                    Action::ToggleRead if !n.read => self.keep(Notification {
                        read: true,
                        ..n.clone()
                    }),
                    Action::ToggleRead | Action::Delete | Action::ToggleArchive => self.kept.retain(|k| k.id != n.id),
                    Action::TogglePin => {}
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
        let lay = self.layout(panel, dpi, measure);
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
        let body_y = d.y + s(150);
        f.rect(Rect::new(d.x + pad, body_y - s(12), w, 1), t.divider, 1.0);
        let body = if n.body.trim().is_empty() {
            tr(l, "（沒有內容）", "(no content)").to_string()
        } else {
            n.body.clone()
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
mod tests {
    use super::*;
    use nlm_core::notification::Source;
    use nlm_fluent::frame::{ApproxMeasure, Op};
    use nlm_fluent::theme::Accent;

    fn n(id: i64, read: bool) -> Notification {
        Notification {
            id,
            received_at: 1_800_000_000,
            source: Source::Smtp,
            origin: "192.168.137.92".into(),
            severity: Severity::Warning,
            title: format!("n{id}"),
            body: "\n  Disk 3 SMART warning\nmore".into(),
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
        assert_eq!(p.bulk_items().len(), 2);
    }

    /// Tor ui-design §6.4–6.5: 批次動作 is a menu button (28 high) whose actions open in a
    /// popup menu 4 px below it, left-aligned, not a drop-down over the button.
    #[test]
    fn bulk_actions_are_a_popup_menu() {
        let m = ApproxMeasure { dpi: 96 };
        let mut p = InboxPage::new(Lang::Zh, 0);
        let now = std::time::Instant::now();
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
}
