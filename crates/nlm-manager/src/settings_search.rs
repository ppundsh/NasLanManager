//! "Find a setting" (Tor ui-design §5.2, §6.7): the title-bar search box on the Settings page,
//! its results panel and the index it searches.
//!
//! The index holds the labels every settings page draws (card titles and setting names, see
//! [`crate::form::label`]), recorded by laying each page out off-screen once; it is built on
//! the first non-empty query and dropped when the query is cleared, so it follows the data.

use crate::settings_home::SetSub;
use crate::text::{tr, Lang};
use nlm_fluent::anim::EaseInOut;
use nlm_fluent::color::rgb;
use nlm_fluent::frame::{Align, Font, Frame, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput::{any_char, Edit, Key, TextInput};
use nlm_fluent::theme::Theme;
use nlm_fluent::Rect;
use std::time::Instant;

/// At most this many results are listed.
pub const MAX_HITS: usize = 14;
/// Height of a result row and the panel's inner padding, in design pixels.
const ROW_H: i32 = 42;
const PAD: i32 = 7;
/// The panel is at least this wide.
const MIN_W: i32 = 214;
/// The panel opens over 0.16 s (eased height, content sliding in from at most 20 px above).
const OPEN_MS: u64 = 160;

/// A setting that can be found: its label, the area that shows it, and "設定 › … › …".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub label: String,
    pub sub: SetSub,
    pub path: String,
}

/// Turns the labels recorded on each page into the index. A label on the Settings top level
/// that names an area opens that area; anything else opens the page it was drawn on. Empty
/// labels and repeats within one page are dropped.
pub fn assemble(l: Lang, pages: Vec<(SetSub, Vec<String>)>) -> Vec<Entry> {
    let root = SetSub::Home.title(l);
    let mut out: Vec<Entry> = Vec::new();
    for (page, labels) in pages {
        for label in labels {
            let label = label.trim().to_string();
            if label.is_empty() {
                continue;
            }
            let (sub, path) = match SetSub::ALL
                .into_iter()
                .find(|s| page == SetSub::Home && *s != SetSub::Home && s.title(l) == label)
            {
                Some(area) => (area, format!("{root} › {}", area.group(l))),
                None if page == SetSub::Home => (page, format!("{root} › {}", page.group(l))),
                None => (page, format!("{root} › {} › {}", page.group(l), page.title(l))),
            };
            if !out.iter().any(|e| e.label == label && e.sub == sub) {
                out.push(Entry { label, sub, path });
            }
        }
    }
    out
}

/// The entries whose label contains `query` (case ignored): those starting with it first,
/// then shorter labels, at most [`MAX_HITS`].
pub fn search<'a>(index: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<&Entry> = index.iter().filter(|e| e.label.to_lowercase().contains(&q)).collect();
    hits.sort_by_key(|e| (!e.label.to_lowercase().starts_with(&q), e.label.chars().count()));
    hits.truncate(MAX_HITS);
    hits
}

/// Moves a selection among `n` results one step, wrapping at either end.
pub fn step(sel: usize, n: usize, down: bool) -> usize {
    if n == 0 {
        return 0;
    }
    let sel = sel.min(n - 1);
    if down {
        (sel + 1) % n
    } else {
        (sel + n - 1) % n
    }
}

/// What a key did to the search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindReply {
    /// Not focused: the key is not ours.
    Ignored,
    Repaint,
    /// The query changed (the index may need building).
    Changed,
    /// A result was chosen.
    Open(Entry),
    Clipboard(String),
}

/// The search box, its focus and results.
pub struct Finder {
    pub input: TextInput,
    pub focus: bool,
    /// Built on demand (see the module docs).
    pub index: Option<Vec<Entry>>,
    pub sel: usize,
    /// The box as last painted (window coordinates; above the client area, y < 0).
    pub field: Option<Rect>,
    /// The DPI of the last paint (for hit-testing the panel from the title bar).
    pub dpi: u32,
    open: EaseInOut,
    shown: bool,
}

impl Default for Finder {
    fn default() -> Self {
        let mut input = TextInput::new("", 64, any_char);
        input.search = true;
        Self {
            input,
            focus: false,
            index: None,
            sel: 0,
            field: None,
            dpi: 96,
            open: EaseInOut::settled(),
            shown: false,
        }
    }
}

impl Finder {
    pub fn query(&self) -> &str {
        self.input.text()
    }

    /// The results now (empty without an index).
    pub fn hits(&self) -> Vec<&Entry> {
        self.index
            .as_deref()
            .map(|i| search(i, self.query()))
            .unwrap_or_default()
    }

    /// The panel shows while the box has focus and a query.
    pub fn visible(&self) -> bool {
        self.focus && !self.query().trim().is_empty()
    }

    /// Notes whether the panel shows now; it opens with an animation each time it appears.
    pub fn sync(&mut self, now: Instant) {
        let v = self.visible();
        if v && !self.shown {
            self.open = EaseInOut::start(now, OPEN_MS);
        }
        self.shown = v;
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.shown && !self.open.done(now)
    }

    /// Clears the query and drops the index (it is rebuilt from the data on the next query).
    pub fn clear(&mut self) {
        self.input.set_text("");
        self.index = None;
        self.sel = 0;
    }

    /// Leaves the box (the query stays, as in Tor; the panel hides).
    pub fn blur(&mut self) -> bool {
        let was = self.focus;
        self.focus = false;
        self.shown = false;
        was
    }

    /// The results panel at its full size, under the box.
    pub fn panel_rect(&self, dpi: u32) -> Option<Rect> {
        let field = self.field?;
        if !self.visible() {
            return None;
        }
        let s = |v| scale(v, dpi);
        let n = self.hits().len() as i32;
        let h = if n == 0 { s(ROW_H) } else { n * s(ROW_H) + 2 * s(PAD) };
        let w = field.w.max(s(MIN_W));
        Some(Rect::new(field.right() - w, field.bottom() + s(4), w, h))
    }

    fn row_rect(panel: Rect, i: usize, dpi: u32) -> Rect {
        let s = |v| scale(v, dpi);
        Rect::new(
            panel.x + s(PAD),
            panel.y + s(PAD) + i as i32 * s(ROW_H),
            panel.w - 2 * s(PAD),
            s(ROW_H),
        )
    }

    /// The result row under a point, if the panel shows one there.
    pub fn row_at(&self, x: i32, y: i32, dpi: u32) -> Option<usize> {
        let panel = self.panel_rect(dpi)?;
        (0..self.hits().len()).find(|&i| Self::row_rect(panel, i, dpi).contains(x, y))
    }

    /// Typing in the box; ↑ / ↓ move the selection, Enter opens it, Esc clears the query
    /// (or, when empty, leaves the box).
    pub fn key(&mut self, k: &Key, now: Instant) -> FindReply {
        if !self.focus {
            return FindReply::Ignored;
        }
        let reply = match k {
            Key::Up | Key::Down => {
                self.sel = step(self.sel, self.hits().len(), *k == Key::Down);
                FindReply::Repaint
            }
            Key::Enter => match self.hits().get(self.sel) {
                Some(e) => FindReply::Open((*e).clone()),
                None => FindReply::Repaint,
            },
            Key::Escape => {
                if self.query().is_empty() {
                    self.blur();
                    FindReply::Repaint
                } else {
                    self.clear();
                    FindReply::Changed
                }
            }
            _ => match self.input.key(k) {
                Edit::Changed => {
                    self.sel = 0;
                    if self.query().trim().is_empty() {
                        self.index = None;
                    }
                    FindReply::Changed
                }
                Edit::Clipboard(t, cut) => {
                    if cut {
                        self.sel = 0;
                    }
                    FindReply::Clipboard(t)
                }
                _ => FindReply::Repaint,
            },
        };
        self.sync(now);
        reply
    }

    /// Paints the box and, below it, the results panel (window coordinates).
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        f: &mut Frame,
        l: Lang,
        hovered: bool,
        t: &Theme,
        dpi: u32,
        ms: &dyn Measure,
        now: Instant,
    ) {
        let Some(field) = self.field else { return };
        let ph = tr(l, "尋找設定", "Find a setting");
        self.input.paint(f, field, self.focus, hovered, false, ph, t, dpi, ms);
        let Some(full) = self.panel_rect(dpi) else { return };
        let s = |v| scale(v, dpi);
        let e = self.open.value(now);
        let h = ((full.h as f32) * e).round() as i32;
        if h <= 0 {
            return;
        }
        let shift = -((1.0 - e) * (full.h as f32 * 0.2).min(s(20) as f32)).round() as i32;
        let vis = Rect::new(full.x, full.y, full.w, h);
        let radius = s(m::RADIUS_CARD) as f32;
        // Shadow 0,8 blur 24 (α 50 light / 110 dark), tinted card and its edge.
        f.shadow(vis, radius, s(12), s(8), if t.dark { 110.0 } else { 50.0 } / 255.0);
        let tint = if t.dark {
            (rgb(44, 40, 40), 236.0)
        } else {
            (rgb(249, 249, 249), 238.0)
        };
        f.round_rect(vis, radius, tint.0, tint.1 / 255.0, Some((t.btn_border, 1.0)));
        let mut c = Frame::default();
        let hits = self.hits();
        if hits.is_empty() {
            c.text(
                Rect::new(full.x + s(12), full.y, full.w - s(24), full.h),
                tr(l, "找不到設定", "No matching setting"),
                Font::Body,
                t.text_secondary,
                Align::Left,
            );
        }
        for (i, hit) in hits.iter().enumerate() {
            let r = Self::row_rect(full, i, dpi);
            if i == self.sel {
                c.round_rect(r, s(4) as f32, t.btn_hover_bg, 1.0, None);
                c.pill(
                    Rect::new(r.x + s(2), r.y + (r.h - s(16)) / 2, s(3).max(2), s(16)),
                    t.accent.base,
                    1.0,
                );
            }
            c.text(
                Rect::new(r.x + s(12), r.y + s(5), r.w - s(18), s(18)),
                hit.label.as_str(),
                Font::Body,
                t.text_primary,
                Align::Left,
            );
            c.text(
                Rect::new(r.x + s(12), r.bottom() - s(5) - s(16), r.w - s(18), s(16)),
                hit.path.as_str(),
                Font::Caption,
                t.text_secondary,
                Align::Left,
            );
        }
        c.translate(0, shift);
        f.append_clipped(c, vis);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str) -> Entry {
        Entry {
            label: label.into(),
            sub: SetSub::Smtp,
            path: String::new(),
        }
    }

    #[test]
    fn labels_starting_with_the_query_come_first_then_shorter() {
        let index = vec![
            entry("SMTP 連接埠"),
            entry("允許的連接埠範圍"),
            entry("連接埠"),
            entry("連接埠（UDP）"),
            entry("帳號"),
        ];
        let got: Vec<&str> = search(&index, "連接埠").iter().map(|e| e.label.as_str()).collect();
        assert_eq!(got, vec!["連接埠", "連接埠（UDP）", "SMTP 連接埠", "允許的連接埠範圍"]);
        // Case is ignored; blank finds nothing.
        assert_eq!(search(&index, "smtp").len(), 1);
        assert!(search(&index, "  ").is_empty());
    }

    #[test]
    fn at_most_fourteen_hits() {
        let index: Vec<Entry> = (0..30).map(|i| entry(&format!("埠 {i}"))).collect();
        assert_eq!(search(&index, "埠").len(), MAX_HITS);
    }

    #[test]
    fn selection_wraps_both_ways() {
        assert_eq!(step(0, 3, false), 2);
        assert_eq!(step(2, 3, true), 0);
        assert_eq!(step(1, 3, true), 2);
        assert_eq!(step(0, 0, true), 0);
        // A selection left past the end (the list got shorter) starts from the last row.
        assert_eq!(step(9, 3, true), 0);
    }

    #[test]
    fn area_names_on_the_top_level_open_the_area() {
        let l = Lang::Zh;
        let idx = assemble(
            l,
            vec![
                (
                    SetSub::Home,
                    vec!["時間服務（NTP）".into(), "語言".into(), "語言".into(), " ".into()],
                ),
                (SetSub::Ups, vec!["剩餘時間校正".into()]),
            ],
        );
        assert_eq!(idx.len(), 3);
        assert_eq!(idx[0].sub, SetSub::Ntp);
        assert_eq!(idx[0].path, "設定 › 裝置");
        assert_eq!(idx[1].sub, SetSub::Home);
        assert_eq!(idx[2].path, "設定 › 裝置 › UPS 與自動關機");
    }

    /// The "lost connection" switch is found by its name in every language; the result's
    /// label is the one its page records, so it can be scrolled to.
    #[test]
    fn the_link_loss_setting_is_found() {
        use crate::bridge::{UiEvent, UpsView};
        use crate::form::FormPage;
        let m = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
        for (l, queries, name) in [
            (Lang::Zh, ["失去 UPS", "連線時也關機"], "失去 UPS 連線時也關機"),
            (
                Lang::En,
                ["connection is lost", "shut down when"],
                "Also shut down when the UPS connection is lost",
            ),
            (
                Lang::Ja,
                ["接続が失われた", "UPS との接続"],
                "UPS との接続が失われた場合もシャットダウン",
            ),
        ] {
            let mut page = crate::ups::UpsPage::settings(l);
            let mut config = nlm_core::ups::UpsConfig::default();
            config.shutdown.enabled = true;
            page.apply(UiEvent::Ups(Box::new(UpsView {
                config,
                status: Default::default(),
                host: "192.168.137.1".parse().unwrap(),
                reservations: Vec::new(),
            })));
            let (_, labels) = crate::form::record_labels(|| page.build(Rect::new(0, 0, 945, 700), 96, &m));
            let index = assemble(l, vec![(SetSub::Ups, labels.into_iter().map(|(t, _)| t).collect())]);
            for q in queries {
                let hits = search(&index, q);
                assert!(
                    hits.iter().any(|e| e.label == name && e.sub == SetSub::Ups),
                    "{q}: {hits:?}"
                );
            }
        }
    }

    #[test]
    fn keys_move_open_and_clear() {
        let now = Instant::now();
        let mut f = Finder {
            focus: true,
            index: Some(vec![entry("埠 A"), entry("埠 B")]),
            ..Finder::default()
        };
        assert_eq!(f.key(&Key::Char('埠'), now), FindReply::Changed);
        assert!(f.visible());
        assert_eq!(f.key(&Key::Up, now), FindReply::Repaint);
        assert_eq!(f.sel, 1);
        assert_eq!(f.key(&Key::Enter, now), FindReply::Open(entry("埠 B")));
        assert_eq!(f.key(&Key::Escape, now), FindReply::Changed);
        assert!(f.query().is_empty() && f.index.is_none() && f.focus);
        f.key(&Key::Escape, now);
        assert!(!f.focus);
        assert_eq!(f.key(&Key::Char('x'), now), FindReply::Ignored);
    }
}
