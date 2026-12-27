//! A small retained layout for form-like pages (UPS, NAS, About): a page builds a list of
//! elements each frame; painting and hit-testing both use that list, so they never disagree.

use crate::text::{tr, Lang};
use nlm_fluent::anim::{Fade, TimedSpring};
use nlm_fluent::color::Rgb;
use nlm_fluent::frame::{Align, Font, Frame, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput::{Edit, Key, KeyReply, TextInput};
use nlm_fluent::theme::Theme;
use nlm_fluent::widgets::{self, Interaction, ScrollBar};
use nlm_fluent::Rect;
use std::collections::HashMap;
use std::hash::Hash;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Primary,
    Secondary,
    Muted,
    Ok,
    Err,
    Caution,
    Accent,
}

pub fn color(t: &Theme, tone: Tone) -> Rgb {
    match tone {
        Tone::Primary => t.text_primary,
        Tone::Secondary => t.text_secondary,
        Tone::Muted => t.text_muted,
        Tone::Ok => t.status_ok,
        Tone::Err => t.status_err,
        Tone::Caution => t.caution_text,
        Tone::Accent => t.accent.base,
    }
}

/// Segoe Fluent Icons "Refresh".
pub const REFRESH: char = '\u{E72C}';

pub enum El<H, F> {
    Card(Rect),
    Text(Rect, String, Font, Tone),
    /// Wrapped text (several lines); size the rectangle with [`para_lines`].
    Para(Rect, String, Font, Tone),
    /// (rect, hit, label, primary/selected, enabled)
    Button(Rect, H, String, bool, bool),
    /// Borderless text button (doc §9.1: "詳細 ›", 測試, 編輯…): fill only when pointed at.
    /// (rect, hit, label, enabled)
    Subtle(Rect, H, String, bool),
    /// Borderless icon button with its name in a tooltip while pointed at.
    /// (rect, hit, glyph, tooltip, enabled)
    Icon(Rect, H, char, String, bool),
    /// Neutral button whose action needs administrator rights (UAC shield + label).
    Admin(Rect, H, String, bool),
    /// Restricts what follows to a rectangle (`None`: back to the page), for a list that
    /// scrolls inside its card.
    Clip(Option<Rect>),
    /// (rect, hit, on, enabled)
    Toggle(Rect, H, bool, bool),
    Input(Rect, F, &'static str),
    /// A filled rectangle (bars, chart bands).
    Fill(Rect, Tone, f32),
    /// A polyline (charts).
    Line(Vec<(f32, f32)>, f32, Tone),
    /// Text centred in the rectangle.
    Center(Rect, String, Font, Tone),
    /// Text right-aligned in the rectangle.
    Right(Rect, String, Font, Tone),
    /// A filled circle (cx, cy, radius, tone, alpha).
    Dot(f32, f32, f32, Tone, f32),
    /// A disc of the card colour (cx, cy, radius): keeps lines off an icon on a chart.
    Halo(f32, f32, f32),
    /// 2 px seam in the page colour across a card (doc §6: between a card's header and its
    /// content, and between groups of settings).
    Seam(Rect),
    /// A clickable row (an expander's header, a settings link): highlights under the pointer
    /// (doc §6 expander hover / press). Push it before the row's texts.
    Row(Rect, H, bool),
    /// A Segoe Fluent Icons glyph centred in the rectangle (chevrons, icons).
    Glyph(Rect, char, u8, Tone),
    /// Pointer read-out of a chart (doc "chart hover"): vertical line, dots, value box.
    Probe(Box<Probe>),
    /// Command-bar trigger (doc §9.1) that opens a menu.
    Trigger(Rect, H, String, bool),
    /// An open menu (doc §9): the flyout and the action of each item.
    Menu(Box<nlm_fluent::flyout::Flyout>, Vec<H>),
    /// A dialog's box (doc §10); its y and height are set by [`end_dialog`].
    Dialog(Rect),
    /// A button for an action that cuts power: red (rect, hit, label, enabled, armed = the
    /// next click runs it).
    Danger(Rect, H, String, bool, bool),
    /// An invisible click area (a chart that zooms where it is clicked).
    Zone(Rect, H),
    /// A segmented control (Tor ui-design §6.2): (outer rect, segments, enabled); build it
    /// with [`segments`].
    Segments(Rect, Vec<Seg<H>>, bool),
    /// The morphing chevron of a collapsible card or expandable row (Tor ui-design §5.4),
    /// centred in the rectangle: (rect, key, open). It follows a standard spring by key.
    Chevron(Rect, String, bool),
    /// The start of collapsible content (Tor ui-design §5.4): (x, top and width of the
    /// content, key, open, progress). Lay the content out in full after it, then
    /// [`El::FoldEnd`] with its bottom; [`apply_folds`] turns the progress into the
    /// placeholder height, the slide and the fade. Push it closed too (with no content), so
    /// the first opening animates; build the content while [`Form::fold_shown`].
    Fold(Rect, String, bool, f32),
    /// The end of collapsible content: its bottom (y) laid out in full.
    FoldEnd(i32),
    /// The start of a message line on its way in or out ([`Notice`]), up to the next
    /// [`El::FoldEnd`]: (what is seen of it, opacity, still moving). Unlike an
    /// [`El::Fold`], it is laid out as far as it has come, and so is all below it: a
    /// dialog's size and the page's height follow it.
    Reveal(Rect, f32, bool),
    /// A dialog's confirm button (Tor ui-design §6.5): the primary (accent) look, with the
    /// UAC shield when it needs administrator rights: (rect, hit, label, admin, enabled).
    /// Build it with [`dialog_buttons`].
    Confirm(Rect, H, String, bool, bool),
}

/// How far a fold `h` high moves at progress `t` (Tor ui-design §5.4): (what follows it up,
/// its content up).
fn fold_offsets(h: i32, t: f32) -> (i32, i32) {
    let hidden = 1.0 - t.clamp(0.0, 1.0);
    let part = |n: i32| (hidden * n as f32).round() as i32;
    (part(h), part(h.min(20)))
}

/// What is seen of a fold `h` high now: 14 px wider each side.
fn fold_clip(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(x - 14, y, w + 28, h)
}

/// The opacity of a fold's content at progress `t`: 1.35 × t.
fn fold_alpha(t: f32) -> f32 {
    (t * 1.35).min(1.0)
}

/// Applies each fold's progress `t` (from `value(key, open)`) to the laid-out elements
/// (Tor ui-design §5.4): what follows moves up by (1 − t) × height, a card holding the fold
/// shrinks the same, the content moves up by (1 − t) × min(height, 20); the fold marker
/// becomes the clip (the placeholder, 14 px wider each side) and keeps `t`.
pub fn apply_folds<H, F>(els: &mut [El<H, F>], value: &dyn Fn(&str, bool) -> f32) {
    let mut i = 0;
    while i < els.len() {
        let El::Fold(area, key, open, _) = &els[i] else {
            i += 1;
            continue;
        };
        let (area, t) = (*area, value(key, *open));
        let end = (i + 1..els.len()).find(|&j| matches!(els[j], El::FoldEnd(_)));
        let Some(end) = end else { break };
        let El::FoldEnd(bottom) = els[end] else { break };
        let h = (bottom - area.y).max(0);
        let (collapse, rise) = fold_offsets(h, t);
        for e in els[..i].iter_mut() {
            if let El::Card(r) = e {
                if r.y <= area.y && r.bottom() >= bottom {
                    r.h -= collapse;
                }
            }
        }
        for e in els[i + 1..end].iter_mut() {
            e.shift(-rise);
        }
        for e in els[end + 1..].iter_mut() {
            e.shift(-collapse);
        }
        if let El::Fold(r, _, _, k) = &mut els[i] {
            *r = fold_clip(area.x, area.y, area.w, h - collapse);
            *k = t;
        }
        if let El::FoldEnd(b) = &mut els[end] {
            *b -= collapse;
        }
        i = end + 1;
    }
}

/// One segment of [`El::Segments`].
#[derive(Debug, Clone, PartialEq)]
pub struct Seg<H> {
    pub hit: H,
    pub label: String,
    pub selected: bool,
    pub rect: Rect,
    /// This choice is possible (an impossible one is greyed and takes no clicks).
    pub enabled: bool,
}

/// Lays out a segmented control at (x, y) (Tor ui-design §6.2): 28 high, each segment its
/// text + 28 wide and 24 high, inset 2 px in the outer shape. Returns the outer rectangle.
pub fn segments<H: Copy, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    items: &[(H, &str, bool)],
    enabled: bool,
    dpi: u32,
    m: &dyn Measure,
) -> Rect {
    let each: Vec<(H, &str, bool, bool)> = items.iter().map(|(h, l, sel)| (*h, *l, *sel, true)).collect();
    segments_each(v, x, y, &each, enabled, dpi, m)
}

/// [`segments`] where each choice says whether it is possible: (hit, label, selected,
/// possible).
pub fn segments_each<H: Copy, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    items: &[(H, &str, bool, bool)],
    enabled: bool,
    dpi: u32,
    m: &dyn Measure,
) -> Rect {
    let s = |n| scale(n, dpi);
    let inset = s(2);
    let mut sx = x + inset;
    let mut segs = Vec::with_capacity(items.len());
    for (hit, label, selected, possible) in items {
        let w = bw(m, label, dpi);
        segs.push(Seg {
            hit: *hit,
            label: (*label).to_string(),
            selected: *selected,
            rect: Rect::new(sx, y + inset, w, s(28) - 2 * inset),
            enabled: *possible,
        });
        sx += w;
    }
    let outer = Rect::new(x, y, sx - x + inset, s(28));
    v.push(El::Segments(outer, segs, enabled));
    outer
}

/// What a chart shows under the pointer: for each sample position, the title (time) and the
/// values with the y of their dots.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Probe {
    pub area: Rect,
    pub points: Vec<ProbePoint>,
    /// Charts with the same non-zero group share the read-out: pointing at one shows the
    /// same moment on all of them (they share the time axis).
    pub group: u8,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProbePoint {
    pub x: f32,
    pub title: String,
    /// (dot y, "name: value", tone)
    pub values: Vec<(f32, String, Tone)>,
    /// Events at this moment (text, tone): listed only on the chart under the pointer.
    pub events: Vec<(String, Tone)>,
}

/// Events listed in one read-out; the rest are counted ("… +N").
pub const EVENTS_SHOWN: usize = 8;

/// Within this many pixels of an event marker the read-out jumps to the event.
pub const EVENT_SNAP: f32 = 10.0;

/// The lines of a read-out below its title: the values, then (on the chart under the
/// pointer) the events.
pub fn readout_lines(pt: &ProbePoint, with_events: bool) -> Vec<(String, Tone)> {
    let mut out: Vec<(String, Tone)> = pt.values.iter().map(|v| (v.1.clone(), v.2)).collect();
    if with_events {
        out.extend(pt.events.iter().take(EVENTS_SHOWN).cloned());
        if pt.events.len() > EVENTS_SHOWN {
            out.push((format!("… +{}", pt.events.len() - EVENTS_SHOWN), Tone::Muted));
        }
    }
    out
}

impl Probe {
    /// Adds event markers (from [`event_markers`]): their texts join the sample at the same
    /// x, or come as points of their own.
    pub fn with_markers(mut self, marks: Vec<ProbePoint>) -> Self {
        for m in marks {
            match self.points.iter_mut().find(|p| (p.x - m.x).abs() < 1.0) {
                Some(p) => p.events.extend(m.events),
                None => {
                    let at = self.points.partition_point(|p| p.x < m.x);
                    self.points.insert(at, m);
                }
            }
        }
        self
    }

    /// The sample nearest to x (within the area); an event within [`EVENT_SNAP`] wins.
    pub fn nearest(&self, x: i32, y: i32) -> Option<&ProbePoint> {
        if !self.area.inflate(4).contains(x, y) {
            return None;
        }
        self.closest(x as f32)
    }

    /// The sample nearest to x, wherever the pointer is vertically (linked charts).
    pub fn nearest_x(&self, x: i32) -> Option<&ProbePoint> {
        if x < self.area.x - 4 || x > self.area.right() + 4 {
            return None;
        }
        self.closest(x as f32)
    }

    fn closest(&self, x: f32) -> Option<&ProbePoint> {
        let by_distance = |a: &&ProbePoint, b: &&ProbePoint| (a.x - x).abs().total_cmp(&(b.x - x).abs());
        self.points
            .iter()
            .filter(|p| !p.events.is_empty() && (p.x - x).abs() <= EVENT_SNAP)
            .min_by(by_distance)
            .or_else(|| self.points.iter().min_by(by_distance))
    }
}

/// Where a read-out is drawn now: it glides toward the sample under the pointer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Glide {
    pub x: f32,
    pub bx: f32,
    pub by: f32,
    pub ys: Vec<f32>,
}

/// Moves `cur` toward `target`; true while still moving.
fn glide(cur: &mut Glide, target: &Glide, k: f32) -> bool {
    let step = |a: &mut f32, b: f32| {
        *a += (b - *a) * k;
        if (*a - b).abs() < 0.5 {
            *a = b;
        }
        *a != b
    };
    if cur.ys.len() != target.ys.len() {
        cur.ys = target.ys.clone();
    }
    let mut moving = step(&mut cur.x, target.x);
    moving |= step(&mut cur.bx, target.bx);
    moving |= step(&mut cur.by, target.by);
    for (a, b) in cur.ys.iter_mut().zip(&target.ys) {
        moving |= step(a, *b);
    }
    moving
}

/// One line of a read-out: (name, unit, points, tone).
pub type ProbeSeries<'a> = (&'a str, &'a str, &'a [(i64, f64)], Tone);

/// Builds the pointer read-out for a time chart drawn with [`time_chart`] in the same area.
#[allow(clippy::too_many_arguments)]
pub fn chart_probe(
    area: Rect,
    label_w: i32,
    t0: i64,
    t1: i64,
    lo: f64,
    hi: f64,
    series: &[ProbeSeries],
    title: &dyn Fn(i64) -> String,
) -> Probe {
    let chart = Rect::new(area.x + label_w, area.y, (area.w - label_w).max(1), area.h);
    let span = ((t1 - t0) as f32).max(1.0);
    let range = (hi - lo).max(1e-9);
    let px = |ts: i64| chart.x as f32 + (ts - t0) as f32 / span * chart.w as f32;
    let py = |val: f64| chart.bottom() as f32 - ((val.clamp(lo, hi) - lo) / range) as f32 * chart.h as f32;
    let mut times: Vec<i64> = series.iter().flat_map(|s| s.2.iter().map(|p| p.0)).collect();
    times.sort_unstable();
    times.dedup();
    // At most one point per pixel column.
    let mut points: Vec<ProbePoint> = Vec::new();
    for ts in times {
        // Points outside the chart (the sample just before it) have no read-out.
        if ts < t0 || ts > t1 {
            continue;
        }
        let x = px(ts);
        if points.last().is_some_and(|p| (p.x - x).abs() < 1.0) {
            continue;
        }
        let values = series
            .iter()
            .filter_map(|(name, unit, pts, tone)| {
                let i = pts.partition_point(|p| p.0 < ts);
                let p = pts.get(i).filter(|p| p.0 == ts)?;
                Some((py(p.1), format!("{name}：{:.1}{unit}", p.1), *tone))
            })
            .collect::<Vec<_>>();
        if !values.is_empty() {
            points.push(ProbePoint {
                x,
                title: title(ts),
                values,
                events: Vec::new(),
            });
        }
    }
    Probe {
        area: chart,
        points,
        group: 0,
    }
}

/// A chart legend: a swatch in each series' colour and its name, from `x` rightwards (or, with
/// `right`, ending at `x`). `band` items draw a square (backgrounds such as "on battery"),
/// the others a line. The theme decides the colours, so legends never name them in words.
pub fn legend<H, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    items: &[(&str, Tone, bool)],
    right: bool,
    dpi: u32,
    m: &dyn Measure,
) {
    let s = |n| scale(n, dpi);
    let width = |t: &str| s(14) + s(6) + m.text_width(t, Font::Caption) + s(14);
    let total: i32 = items.iter().map(|(t, ..)| width(t)).sum();
    let mut cx = if right { x - total + s(14) } else { x };
    for (text, tone, band) in items {
        if *band {
            v.push(El::Fill(Rect::new(cx, y + s(4), s(12), s(12)), *tone, 0.5));
        } else {
            v.push(El::Fill(Rect::new(cx, y + s(9), s(14), s(3)), *tone, 1.0));
        }
        let w = m.text_width(text, Font::Caption) + s(4);
        v.push(El::Text(
            Rect::new(cx + s(20), y, w, s(20)),
            text.to_string(),
            Font::Caption,
            Tone::Secondary,
        ));
        cx += width(text);
    }
}

/// Lines `text` takes in `w` pixels (an estimate with 10 % to spare: words are not split,
/// so a wrapped line ends a little short).
pub fn para_lines(m: &dyn Measure, text: &str, font: Font, w: i32) -> i32 {
    let total = m.text_width(text, font) * 110 / 100;
    let w = w.max(1);
    ((total + w - 1) / w).max(1)
}

/// Lines `text` takes in `w`: one when it fits (`para_lines` alone keeps a spare 10 %, which
/// would call a fitting line two).
pub fn line_count(ms: &dyn Measure, text: &str, font: Font, w: i32) -> i32 {
    if ms.text_width(text, font) > w {
        para_lines(ms, text, font, w)
    } else {
        1
    }
}

// ---------------------------------------------------------------------------------------------
// Failures a page shows: reading its settings, and the operations it asks for.

/// The longest reason shown, in characters (a few lines of a card).
const REASON_MAX: usize = 300;

/// Why something failed, in the words of the service or the system, as a page shows it: one
/// paragraph without control or invisible characters, of bounded length.
pub fn reason(e: &str) -> String {
    use nlm_core::notification::{sanitize, truncate_chars};
    truncate_chars(sanitize(e, false).trim(), REASON_MAX)
}

/// "Cannot read: why".
pub fn read_failed_text(l: Lang, why: &str) -> String {
    format!("{}{why}", tr(l, "無法讀取：", "Cannot read: "))
}

/// Whether Windows' animation effects are on (Settings › Accessibility › Visual effects).
#[cfg(all(windows, not(test)))]
fn animations_on() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut on = windows::core::BOOL(1);
    // SAFETY: the out pointer is a BOOL, as this query wants.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut windows::core::BOOL as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    on.as_bool()
}

#[cfg(all(not(windows), not(test)))]
fn animations_on() -> bool {
    true
}

#[cfg(test)]
thread_local! {
    /// Stands in for the system setting. Off, so that a test sees the end state at any time
    /// unless it asks for the animation (and sets its page's clock).
    pub(crate) static ANIMATIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn animations_on() -> bool {
    ANIMATIONS.with(|a| a.get())
}

/// The reason of a failure as a line of the page. It slides in and fades in when there is
/// one and goes the same way, as collapsible content does (Tor ui-design §5.4); what it said
/// stays until it is gone. It moves from the moment the reason changes, not from the first
/// paint: a page opened later finds it settled.
#[derive(Debug, Default)]
pub struct Notice {
    why: Option<String>,
    /// The last reason, for the way out.
    last: String,
    fade: Option<Fade>,
}

impl Notice {
    /// The reason from `now` on (`None`: over). Another reason while one is shown takes its
    /// place without moving.
    pub fn set(&mut self, why: Option<String>, now: std::time::Instant) {
        if let Some(w) = &why {
            self.last.clone_from(w);
        }
        if why.is_some() != self.why.is_some() {
            let (from, to) = if why.is_some() { (0.0, 1.0) } else { (1.0, 0.0) };
            let settled = |v| Fade::settled_ms(v, nlm_fluent::anim::FOLD_MS);
            if animations_on() {
                self.fade.get_or_insert_with(|| settled(from)).set(to, now);
            } else {
                self.fade = Some(settled(to));
            }
        }
        self.why = why;
    }

    /// The reason, while there is one.
    pub fn why(&self) -> Option<&str> {
        self.why.as_deref()
    }

    /// What the line says, also on its way out.
    pub fn last(&self) -> &str {
        &self.last
    }

    /// How far the line has come, 0..=1; `None` when there is nothing to lay out.
    pub fn shown(&self, now: std::time::Instant) -> Option<f32> {
        (self.why.is_some() || self.animating(now)).then(|| self.amount(now))
    }

    /// The same for the space kept below the line, `n` in full.
    pub fn part(&self, n: i32, now: std::time::Instant) -> i32 {
        (n as f32 * self.amount(now)).round() as i32
    }

    fn amount(&self, now: std::time::Instant) -> f32 {
        let rest = if self.why.is_some() { 1.0 } else { 0.0 };
        self.fade.as_ref().map_or(rest, |f| f.value(now))
    }

    pub fn animating(&self, now: std::time::Instant) -> bool {
        self.fade.as_ref().is_some_and(|f| f.animating(now))
    }
}

/// Reading the settings a page shows: asked, answered, or failed and why. The reason stays
/// until a read succeeds, also while it is read again.
#[derive(Debug, Default)]
pub struct Reading {
    waiting: bool,
    pub notice: Notice,
}

impl Reading {
    /// The settings were asked for.
    pub fn ask(&mut self) {
        self.waiting = true;
    }

    /// They arrived.
    pub fn done(&mut self, now: std::time::Instant) {
        self.waiting = false;
        self.notice.set(None, now);
    }

    /// They could not be read. An error nobody here waits for is another instance's.
    pub fn fail(&mut self, e: &str, now: std::time::Instant) {
        if std::mem::take(&mut self.waiting) {
            self.notice.set(Some(reason(e)), now);
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.notice.why()
    }

    /// Whether "read again" does something: the last read failed and no other is under way.
    pub fn can_retry(&self) -> bool {
        self.error().is_some() && !self.waiting
    }

    /// Whether what the page holds may be saved from: read, and not being read again. The
    /// controls keep their look during a read (it takes a moment); only a failure greys them.
    pub fn settled(&self) -> bool {
        self.error().is_none() && !self.waiting
    }
}

/// "The operation failed: why".
pub fn operation_failed_text(l: Lang, why: &str) -> String {
    format!("{}{why}", tr(l, "操作失敗：", "The operation failed: "))
}

/// The failure of an operation the page asked for, shown until something it asks for
/// afterwards succeeds: another operation, or a read. Pushed data does not count.
#[derive(Debug, Default)]
pub struct Failure {
    pub notice: Notice,
    /// A read was asked for after the failure.
    reading: bool,
}

impl Failure {
    /// How an operation ended.
    pub fn answered(&mut self, r: Result<(), String>, now: std::time::Instant) {
        self.reading = false;
        self.notice.set(r.err().map(|e| reason(&e)), now);
    }

    /// The page asks for its data.
    pub fn ask(&mut self) {
        self.reading = self.notice.why().is_some();
    }

    /// The data arrived: over, unless the read had started before the failure.
    pub fn read(&mut self, now: std::time::Instant) {
        if self.reading {
            self.clear(now);
        }
    }

    /// "Refresh" was clicked.
    pub fn clear(&mut self, now: std::time::Instant) {
        self.reading = false;
        self.notice.set(None, now);
    }

    /// The line while the failure lasts.
    #[cfg(test)]
    pub fn text(&self, l: Lang) -> Option<String> {
        self.notice.why().map(|w| operation_failed_text(l, w))
    }
}

/// Where a message goes at `y`: the text (wrapped when it does not fit) and, right of it, a
/// flat button.
pub struct MessageRow {
    pub text: Rect,
    pub lines: i32,
    pub button: Rect,
    pub bottom: i32,
}

/// Lays out `text` with a button named `label` in `x .. x + cw`; without one the text takes
/// the whole width.
pub fn message_row(x: i32, y: i32, cw: i32, text: &str, label: Option<&str>, dpi: u32, ms: &dyn Measure) -> MessageRow {
    let s = |n| scale(n, dpi);
    let button = label.map_or(Rect::default(), |b| row_end_rect(x + cw, y + s(16), b, dpi, ms));
    let tw = if label.is_some() { button.x - s(12) - x } else { cw }.max(1);
    let lines = line_count(ms, text, Font::Caption, tw);
    let text = Rect::new(x, y + s(8), tw, lines * s(18) + s(2));
    MessageRow {
        text,
        lines,
        button,
        bottom: text.bottom().max(button.bottom()),
    }
}

impl MessageRow {
    /// The row, laid out from `y` in `x .. x + cw`, as far as it has come (`t`, 0..=1): moved
    /// up with its bottom where what follows begins, and what is seen of it.
    pub fn reveal(mut self, (x, y, cw): (i32, i32, i32), t: f32) -> (Self, Rect) {
        let h = self.bottom - y;
        let (collapse, rise) = fold_offsets(h, t);
        self.text.y -= rise;
        self.button.y -= rise;
        self.bottom -= collapse;
        (self, fold_clip(x, y, cw, h - collapse))
    }
}

/// The opacity of a [`Notice`]'s line that has come as far as `t`.
pub fn reveal_alpha(t: f32) -> f32 {
    fold_alpha(t)
}

/// The line of `notice` saying `text`, as far as it has come, with a button (hit, label,
/// enabled); returns the y below. On its way out the button does nothing.
#[allow(clippy::too_many_arguments)]
pub fn notice_row<H, F>(
    v: &mut Vec<El<H, F>>,
    (x, y, cw): (i32, i32, i32),
    notice: &Notice,
    text: String,
    button: Option<(H, &str, bool)>,
    now: std::time::Instant,
    dpi: u32,
    ms: &dyn Measure,
) -> i32 {
    let Some(t) = notice.shown(now) else { return y };
    let row = message_row(x, y, cw, &text, button.as_ref().map(|b| b.1), dpi, ms);
    let (row, clip) = row.reveal((x, y, cw), t);
    v.push(El::Reveal(clip, fold_alpha(t), notice.animating(now)));
    v.push(message_text(&row, text));
    if let Some((hit, label, enabled)) = button {
        let enabled = enabled && notice.why().is_some();
        v.push(El::Subtle(row.button, hit, label.into(), enabled));
    }
    fold_end(v, row.bottom)
}

/// The message of a failed read with "read again", when there is one; returns the y below.
#[allow(clippy::too_many_arguments)]
pub fn read_error_row<H, F>(
    v: &mut Vec<El<H, F>>,
    at: (i32, i32, i32),
    (reading, connected): (&Reading, bool),
    again: H,
    l: Lang,
    now: std::time::Instant,
    dpi: u32,
    ms: &dyn Measure,
) -> i32 {
    let text = read_failed_text(l, reading.notice.last());
    let button = (again, tr(l, "重新讀取", "Read again"), connected && reading.can_retry());
    notice_row(v, at, &reading.notice, text, Some(button), now, dpi, ms)
}

/// The line of a failed operation, when there is one; returns the y below.
pub fn failure_row<H, F>(
    v: &mut Vec<El<H, F>>,
    at: (i32, i32, i32),
    failure: &Failure,
    l: Lang,
    now: std::time::Instant,
    dpi: u32,
    ms: &dyn Measure,
) -> i32 {
    let text = operation_failed_text(l, failure.notice.last());
    notice_row(v, at, &failure.notice, text, None, now, dpi, ms)
}

/// The text of a [`MessageRow`], in the colour of errors.
pub fn message_text<H, F>(row: &MessageRow, text: String) -> El<H, F> {
    if row.lines > 1 {
        El::Para(row.text, text, Font::Caption, Tone::Err)
    } else {
        El::Text(row.text, text, Font::Caption, Tone::Err)
    }
}

/// Chevron (Segoe Fluent Icons); up and down chevrons morph instead ([`El::Chevron`]).
pub const CHEVRON_RIGHT: char = '\u{E76C}';

// ---------------------------------------------------------------------------------------------
// Settings cards (doc §6, Windows 11 network settings): a header with the title and a status
// line, a seam, then either the settings as "label  value" rows with an Edit button, or the
// boxes to change them with Save / Cancel.

thread_local! {
    /// Labels drawn while "find a setting" lays pages out for its index (None otherwise).
    static LABELS: std::cell::RefCell<Option<Vec<(String, Rect)>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` (a page build) and returns the labels it drew through [`label`]: card titles and
/// setting names, with their rectangles in content coordinates.
pub fn record_labels<R>(f: impl FnOnce() -> R) -> (R, Vec<(String, Rect)>) {
    let outer = LABELS.with(|l| l.borrow_mut().replace(Vec::new()));
    let r = f();
    let got = LABELS
        .with(|l| std::mem::replace(&mut *l.borrow_mut(), outer))
        .unwrap_or_default();
    (r, got)
}

/// Notes a setting's name or a card title drawn at `r` (kept only while recording).
pub fn label(text: &str, r: Rect) {
    LABELS.with(|l| {
        if let Some(v) = l.borrow_mut().as_mut() {
            v.push((text.to_string(), r));
        }
    });
}

/// How long the highlight of a setting found by "find a setting" fades (Tor ui-design §5.2).
pub const HIGHLIGHT_MS: u64 = 2000;

/// The highlight's opacity `now`, started at `start`: accent at α 90, eased out to 0.
pub fn highlight_alpha(start: std::time::Instant, now: std::time::Instant) -> f32 {
    let p = (now.saturating_duration_since(start).as_secs_f32() * 1000.0 / HIGHLIGHT_MS as f32).clamp(0.0, 1.0);
    if p >= 1.0 {
        return 0.0;
    }
    90.0 / 255.0 * (1.0 - nlm_fluent::anim::ease_in_out_cubic(p))
}

/// Label column of a settings row.
pub fn label_w(w: i32) -> i32 {
    (w * 36 / 100).clamp(140, 280)
}

/// Starts a card at `y`; its rectangle is fixed by [`end_card`] once the content is laid out.
pub fn begin_card<H, F>(v: &mut Vec<El<H, F>>, x: i32, y: i32, w: i32) -> usize {
    v.push(El::Card(Rect::new(x, y, w, 0)));
    v.len() - 1
}

/// Sets the card's height; returns its bottom.
/// Starts collapsible content at y (Tor ui-design §5.4): lay it out in full after this while
/// [`Form::fold_shown`], then call [`fold_end`] with its bottom (also when nothing was laid
/// out, so the first opening animates).
pub fn fold_begin<H, F>(v: &mut Vec<El<H, F>>, x: i32, y: i32, w: i32, key: &str, open: bool) {
    v.push(El::Fold(Rect::new(x, y, w, 0), key.to_string(), open, 0.0));
}

/// Ends collapsible content started by [`fold_begin`]; returns `bottom`.
pub fn fold_end<H, F>(v: &mut Vec<El<H, F>>, bottom: i32) -> i32 {
    v.push(El::FoldEnd(bottom));
    bottom
}

pub fn end_card<H, F>(v: &mut [El<H, F>], idx: usize, bottom: i32) -> i32 {
    if let Some(El::Card(r)) = v.get_mut(idx) {
        r.h = (bottom - r.y).max(0);
        return r.bottom();
    }
    bottom
}

/// Card header: title, optional status line under it; returns the y below the header.
pub fn card_header<H, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    w: i32,
    title: &str,
    status: Option<(String, Tone)>,
    dpi: u32,
) -> i32 {
    let s = |n| scale(n, dpi);
    let pad = s(m::CARD_PAD);
    let right = s(150);
    match status {
        Some((text, tone)) => {
            let r = Rect::new(x + pad, y + s(12), w - 2 * pad - right, s(22));
            label(title, r);
            v.push(El::Text(r, title.into(), Font::CardTitle, Tone::Primary));
            v.push(El::Text(
                Rect::new(x + pad, y + s(36), w - 2 * pad - right, s(20)),
                text,
                Font::Caption,
                tone,
            ));
            y + s(66)
        }
        None => {
            let r = Rect::new(x + pad, y + s(15), w - 2 * pad - right, s(22));
            label(title, r);
            v.push(El::Text(r, title.into(), Font::CardTitle, Tone::Primary));
            y + s(52)
        }
    }
}

/// Vertical centre of a header that started at `top` (for its toggle or button).
pub fn header_mid(top: i32, bottom: i32) -> i32 {
    (top + bottom) / 2
}

/// A seam across the card; returns the y below it.
pub fn seam<H, F>(v: &mut Vec<El<H, F>>, x: i32, y: i32, w: i32, dpi: u32) -> i32 {
    v.push(El::Seam(Rect::new(x - 1, y, w + 2, scale(2, dpi))));
    y + scale(2, dpi)
}

/// "label  value" rows (Windows 11 settings style); a value too long for its column wraps
/// onto more lines. Returns the y below them.
pub fn value_rows<H, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    w: i32,
    rows: &[(String, String, Tone)],
    dpi: u32,
    ms: &dyn Measure,
) -> i32 {
    let s = |n| scale(n, dpi);
    let pad = s(m::CARD_PAD);
    let lw = label_w(w);
    let vw = (w - 2 * pad - lw - s(110)).max(s(60));
    let mut y = y + s(10);
    for (k, val, tone) in rows {
        let r = Rect::new(x + pad, y, lw - s(8), s(22));
        label(k, r);
        v.push(El::Text(r, k.clone(), Font::Body, Tone::Secondary));
        let lines = if ms.text_width(val, Font::Body) > vw {
            para_lines(ms, val, Font::Body, vw)
        } else {
            1
        };
        if lines > 1 {
            let h = s(20) * lines + s(2);
            v.push(El::Para(
                Rect::new(x + pad + lw, y + s(1), vw, h),
                val.clone(),
                Font::Body,
                *tone,
            ));
            y += h + s(8);
        } else {
            v.push(El::Text(
                Rect::new(x + pad + lw, y, vw, s(22)),
                val.clone(),
                Font::Body,
                *tone,
            ));
            y += s(28);
        }
    }
    y + s(8)
}

/// A settings row with a box: label on the left, the box in the value column. Returns the
/// box's rectangle; the next row starts at its bottom + 12.
#[allow(clippy::too_many_arguments)]
pub fn field_row<H, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    w: i32,
    label: &str,
    field: F,
    placeholder: &'static str,
    box_w: i32,
    dpi: u32,
) -> Rect {
    let s = |n| scale(n, dpi);
    let pad = s(m::CARD_PAD);
    let lw = label_w(w);
    let r = Rect::new(x + pad, y + s(5), lw - s(8), s(22));
    self::label(label, r);
    v.push(El::Text(r, label.into(), Font::Body, Tone::Secondary));
    let r = Rect::new(x + pad + lw, y, box_w.min(w - 2 * pad - lw), s(32));
    v.push(El::Input(r, field, placeholder));
    r
}

/// The widest box in a [`field_row`] of width `w` that leaves room for a button of width
/// `button` 8 px to its right.
pub fn box_beside(w: i32, button: i32, dpi: u32) -> i32 {
    w - 2 * scale(m::CARD_PAD, dpi) - label_w(w) - scale(8, dpi) - button
}

/// A settings row with any controls: draws the label; returns the x of the value column.
pub fn row_label<H, F>(v: &mut Vec<El<H, F>>, x: i32, y: i32, w: i32, label: &str, dpi: u32) -> i32 {
    let s = |n| scale(n, dpi);
    let pad = s(m::CARD_PAD);
    let lw = label_w(w);
    let r = Rect::new(x + pad, y + s(5), lw - s(8), s(22));
    self::label(label, r);
    v.push(El::Text(r, label.into(), Font::Body, Tone::Secondary));
    x + pad + lw
}

/// Points of a circular arc from `from` to `to` (fractions of a turn, 0 = 12 o'clock,
/// clockwise).
pub fn arc(cx: f32, cy: f32, r: f32, from: f64, to: f64) -> Vec<(f32, f32)> {
    let steps = (((to - from).abs() * 96.0).ceil() as usize).max(2);
    (0..=steps)
        .map(|i| {
            let f = from + (to - from) * i as f64 / steps as f64;
            let a = f * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
            (cx + r * a.cos() as f32, cy + r * a.sin() as f32)
        })
        .collect()
}

/// A ring chart: `parts` are (share, tone) and are drawn clockwise from 12 o'clock; the rest of
/// the ring (if the shares add up to less than 1) is a faint track.
pub fn donut<H, F>(v: &mut Vec<El<H, F>>, cx: f32, cy: f32, r: f32, width: f32, parts: &[(f64, Tone)]) {
    v.push(El::Line(arc(cx, cy, r, 0.0, 1.0), width, Tone::Muted));
    let mut at = 0.0;
    for (share, tone) in parts {
        let share = share.clamp(0.0, 1.0 - at);
        if share > 0.002 {
            v.push(El::Line(arc(cx, cy, r, at, at + share), width, *tone));
        }
        at += share;
    }
}

/// One line of a time chart.
pub struct Series {
    pub points: Vec<(i64, f64)>,
    pub tone: Tone,
    pub width: f32,
    /// Where samples are missing (more than [`NO_DATA_SECS`] apart) the line goes down to 0
    /// and back up instead of breaking or joining across: for a load, "no data" means the UPS
    /// (or this PC) was off.
    pub gap_zero: bool,
}

/// Two history samples further apart than this have no data in between: the history keeps
/// one at least every 10 minutes.
pub const NO_DATA_SECS: i64 = 20 * 60;
/// History older than [`COMPACTED_AFTER_SECS`] is merged into 30-minute rows (the service's
/// daily compaction), up to about 40 minutes apart: only a longer gap there is "no data".
pub const COMPACTED_GAP_SECS: i64 = 45 * 60;
pub const COMPACTED_AFTER_SECS: i64 = 7 * 86_400;

/// Keeps at most the first, lowest, highest and last point of each pixel column (in their
/// order), so a long range draws a few thousand points at most and keeps its peaks.
fn thin(run: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    if run.len() < 8 {
        return run;
    }
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(run.len().min(4096));
    let mut i = 0;
    while i < run.len() {
        let col = run[i].0.floor();
        let mut j = i;
        while j < run.len() && run[j].0.floor() == col {
            j += 1;
        }
        let c = &run[i..j];
        if c.len() <= 4 {
            out.extend_from_slice(c);
        } else {
            let lo = (0..c.len()).min_by(|&a, &b| c[a].1.total_cmp(&c[b].1)).unwrap_or(0);
            let hi = (0..c.len()).max_by(|&a, &b| c[a].1.total_cmp(&c[b].1)).unwrap_or(0);
            let mut keep = [0, lo, hi, c.len() - 1];
            keep.sort_unstable();
            let mut last = usize::MAX;
            for k in keep {
                if k != last {
                    out.push(c[k]);
                    last = k;
                }
            }
        }
        i = j;
    }
    out
}

/// A time chart in `area`: horizontal grid lines with labels on the left (`y_labels` are
/// values between `lo` and `hi`), optional bands (time ranges, e.g. on battery) and lines.
#[allow(clippy::too_many_arguments)]
pub fn time_chart<H, F>(
    v: &mut Vec<El<H, F>>,
    area: Rect,
    dpi: u32,
    label_w: i32,
    t0: i64,
    t1: i64,
    lo: f64,
    hi: f64,
    y_labels: &[(f64, String)],
    bands: &[(i64, i64, Tone)],
    series: &[Series],
) {
    let chart = Rect::new(area.x + label_w, area.y, (area.w - label_w).max(1), area.h);
    let span = ((t1 - t0) as f32).max(1.0);
    let range = (hi - lo).max(1e-9);
    let px = |ts: i64| chart.x as f32 + (ts - t0) as f32 / span * chart.w as f32;
    let py = |val: f64| chart.bottom() as f32 - ((val.clamp(lo, hi) - lo) / range) as f32 * chart.h as f32;
    for (val, label) in y_labels {
        let gy = py(*val) as i32;
        v.push(El::Fill(Rect::new(chart.x, gy, chart.w, 1), Tone::Muted, 0.3));
        v.push(El::Right(
            Rect::new(area.x, gy - scale(9, dpi), label_w - scale(6, dpi), scale(18, dpi)),
            label.clone(),
            Font::Caption,
            Tone::Muted,
        ));
    }
    for (a, b, tone) in bands {
        let (xa, xb) = (px((*a).max(t0)) as i32, px((*b).min(t1)) as i32);
        if xb > xa {
            v.push(El::Fill(Rect::new(xa, chart.y, xb - xa, chart.h), *tone, 0.16));
        }
    }
    for s in series {
        // A gap longer than a tenth of the range breaks the line, but never one shorter
        // than 25 minutes: the history stores a sample at least every 10 minutes, so only
        // a stop (service off, UPS unreachable) leaves a longer gap.
        let gap = ((t1 - t0) / 10).max(25 * 60);
        let mut run: Vec<(f32, f32)> = Vec::new();
        let mut last: Option<i64> = None;
        let clip_gap = if s.gap_zero { COMPACTED_GAP_SECS.max(gap) } else { gap };
        // Thinned ranges: samples about as far apart as their typical spacing are not a
        // gap (2.5 × the median spacing inside the range).
        let spacing = {
            let mut d: Vec<i64> = s
                .points
                .windows(2)
                .filter(|w| w[1].0 >= t0 && w[0].0 <= t1)
                .map(|w| w[1].0 - w[0].0)
                .collect();
            if d.is_empty() {
                0
            } else {
                let mid = d.len() / 2;
                *d.select_nth_unstable(mid).1 * 5 / 2
            }
        };
        let no_data = |l: i64| {
            let base = if l < t1 - COMPACTED_AFTER_SECS {
                COMPACTED_GAP_SECS
            } else {
                NO_DATA_SECS
            };
            base.max(spacing)
        };
        for (ts, val) in &clip_points(&s.points, t0, t1, clip_gap) {
            if s.gap_zero {
                if let Some(l) = last.filter(|l| ts - l > no_data(*l)) {
                    run.push((px(l), py(0.0)));
                    run.push((px(*ts), py(0.0)));
                }
            } else if last.is_some_and(|l| ts - l > gap) && !run.is_empty() {
                let r = thin(std::mem::take(&mut run));
                if r.len() >= 2 {
                    v.push(El::Line(r, s.width, s.tone));
                }
            }
            run.push((px(*ts), py(*val)));
            last = Some(*ts);
        }
        if run.len() >= 2 {
            v.push(El::Line(thin(run), s.width, s.tone));
        } else if let Some((x, y)) = run.first() {
            v.push(El::Dot(*x, *y, s.width * 1.5, s.tone, 1.0));
        }
    }
}

/// How long a chart's lines take to rearrange after its time range changes (Tor ui-design
/// §5.5, ease-in-out).
pub const MORPH_MS: u64 = 450;

/// The line of `points` as drawn on a chart `chart` (the plot area, without the labels)
/// for the window `t0..t1` and values `lo..hi`, as fractions of the chart's width and
/// height (Tor `line_on_screen`). Gaps are joined: this is only the shape that rearranges.
pub fn line_on_screen(points: &[(i64, f64)], t0: i64, t1: i64, lo: f64, hi: f64) -> Vec<(f32, f32)> {
    let span = ((t1 - t0) as f64).max(1.0);
    let range = (hi - lo).max(1e-9);
    clip_points(points, t0, t1, i64::MAX)
        .into_iter()
        .map(|(ts, val)| {
            (
                ((ts - t0) as f64 / span) as f32,
                (1.0 - (val.clamp(lo, hi) - lo) / range) as f32,
            )
        })
        .collect()
}

/// The point at `f` (0–1) of the length of `line` (fractions of a `w` × `h` chart).
fn along(line: &[(f32, f32)], cum: &[f32], f: f32) -> (f32, f32) {
    let total = *cum.last().unwrap_or(&0.0);
    if line.len() < 2 || total <= 0.0 {
        return line.first().copied().unwrap_or((0.0, 1.0));
    }
    let want = f.clamp(0.0, 1.0) * total;
    let i = cum.partition_point(|c| *c < want).clamp(1, line.len() - 1);
    let (a, b) = (line[i - 1], line[i]);
    let seg = (cum[i] - cum[i - 1]).max(1e-9);
    let k = ((want - cum[i - 1]) / seg).clamp(0.0, 1.0);
    (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k)
}

fn lengths(line: &[(f32, f32)], w: f32, h: f32) -> Vec<f32> {
    let mut cum = Vec::with_capacity(line.len());
    let mut acc = 0.0;
    for (i, p) in line.iter().enumerate() {
        if i > 0 {
            let q = line[i - 1];
            acc += (((p.0 - q.0) * w).powi(2) + ((p.1 - q.1) * h).powi(2)).sqrt();
        }
        cum.push(acc);
    }
    cum
}

/// The line `from` rearranging into `to` at eased progress `e` (Tor `morph_line`): the one
/// with more vertices sets the count, so neither shape loses detail, and each vertex goes
/// from the point at the same fraction of the length of one line to that of the other.
/// Both are fractions of a `w` × `h` chart (length is measured in pixels).
pub fn morph_line(from: &[(f32, f32)], to: &[(f32, f32)], e: f32, w: f32, h: f32) -> Vec<(f32, f32)> {
    if from.is_empty() || e >= 1.0 {
        return to.to_vec();
    }
    if to.is_empty() {
        return from.to_vec();
    }
    let n = from.len().max(to.len()).max(2);
    let (ca, cb) = (lengths(from, w, h), lengths(to, w, h));
    (0..n)
        .map(|i| {
            let f = i as f32 / (n - 1) as f32;
            let (a, b) = (along(from, &ca, f), along(to, &cb, f));
            (a.0 + (b.0 - a.0) * e, a.1 + (b.1 - a.1) * e)
        })
        .collect()
}

/// An event shown on a time chart (doc "chart event markers").
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    pub ts: i64,
    /// `Err`, `Caution` or anything else (information).
    pub tone: Tone,
    pub text: String,
}

fn marker_rank(t: Tone) -> u8 {
    match t {
        Tone::Err => 2,
        Tone::Caution => 1,
        _ => 0,
    }
}

/// (x, most severe tone, (time, tone, text) of each) of the markers in [t0, t1] on the chart
/// in `area`, in time order, merged when closer than the icon.
type MarkerGroup = (f32, Tone, Vec<(i64, Tone, String)>);

fn marker_groups(area: Rect, dpi: u32, label_w: i32, t0: i64, t1: i64, marks: &[Marker]) -> (Rect, Vec<MarkerGroup>) {
    let chart = Rect::new(area.x + label_w, area.y, (area.w - label_w).max(1), area.h);
    let span = ((t1 - t0) as f32).max(1.0);
    let px = |ts: i64| chart.x as f32 + (ts - t0) as f32 / span * chart.w as f32;
    let icon = scale(14, dpi);
    let mut groups: Vec<MarkerGroup> = Vec::new();
    let mut sorted: Vec<&Marker> = marks.iter().filter(|m| m.ts >= t0 && m.ts <= t1).collect();
    sorted.sort_by_key(|m| m.ts);
    for m in sorted {
        let x = px(m.ts);
        match groups.last_mut() {
            Some(g) if x - g.0 < icon as f32 => {
                if marker_rank(m.tone) > marker_rank(g.1) {
                    g.1 = m.tone;
                }
                g.2.push((m.ts, m.tone, m.text.clone()));
            }
            _ => groups.push((x, m.tone, vec![(m.ts, m.tone, m.text.clone())])),
        }
    }
    (chart, groups)
}

/// Markers for `marks` on the chart in `area` (same `label_w`, `t0`, `t1` as its
/// [`time_chart`]), first phase: a faint vertical line, behind the chart's lines (push it
/// before them). Markers closer than the icon are merged. Their texts join the chart's
/// read-out through [`Probe::with_markers`] (the returned points). The icons come from
/// [`event_icons`], after the lines.
#[allow(clippy::too_many_arguments)]
pub fn event_markers<H, F>(
    v: &mut Vec<El<H, F>>,
    area: Rect,
    dpi: u32,
    label_w: i32,
    t0: i64,
    t1: i64,
    marks: &[Marker],
    title: &dyn Fn(i64) -> String,
) -> Vec<ProbePoint> {
    let icon = scale(14, dpi);
    let (chart, groups) = marker_groups(area, dpi, label_w, t0, t1, marks);
    let mut out = Vec::with_capacity(groups.len());
    for (x, tone, texts) in groups {
        let line = if marker_rank(tone) == 0 { Tone::Muted } else { tone };
        // The icon sits inside the top of the chart (titles and legends are above it).
        v.push(El::Fill(
            Rect::new(
                x.round() as i32,
                chart.y + icon,
                scale(1, dpi).max(1),
                (chart.h - icon).max(0),
            ),
            line,
            0.45,
        ));
        out.push(ProbePoint {
            x,
            title: title(texts[0].0),
            values: Vec::new(),
            events: texts.into_iter().map(|(_, t, text)| (text, t)).collect(),
        });
    }
    out
}

/// Second phase of [`event_markers`] (same arguments): the icons at the top of the chart,
/// each on a disc of the card colour, pushed after the chart's lines so no curve covers
/// them; the most severe icon of merged markers.
#[allow(clippy::too_many_arguments)]
pub fn event_icons<H, F>(
    v: &mut Vec<El<H, F>>,
    area: Rect,
    dpi: u32,
    label_w: i32,
    t0: i64,
    t1: i64,
    marks: &[Marker],
) {
    let icon = scale(14, dpi);
    let (chart, groups) = marker_groups(area, dpi, label_w, t0, t1, marks);
    for (x, tone, _) in groups {
        let xi = x.round() as i32;
        let glyph = match tone {
            Tone::Err => '\u{EA39}',     // ErrorBadge
            Tone::Caution => '\u{E7BA}', // Warning
            _ => '\u{E946}',             // Info
        };
        let r = Rect::new(xi - icon / 2, chart.y, icon, icon);
        v.push(El::Halo(
            r.x as f32 + r.w as f32 / 2.0,
            r.y as f32 + r.h as f32 / 2.0,
            icon as f32 / 2.0 + scale(2, dpi) as f32,
        ));
        v.push(El::Glyph(
            r,
            glyph,
            scale(12, dpi) as u8,
            if marker_rank(tone) == 0 { Tone::Secondary } else { tone },
        ));
    }
}

/// The points of a line inside [t0, t1]: a segment that crosses an edge (and is not a gap
/// longer than `gap`) is cut there, so the line reaches the edge instead of starting at the
/// first sample inside.
pub fn clip_points(points: &[(i64, f64)], t0: i64, t1: i64, gap: i64) -> Vec<(i64, f64)> {
    let at = |a: (i64, f64), b: (i64, f64), t: i64| {
        let k = (t - a.0) as f64 / (b.0 - a.0).max(1) as f64;
        (t, a.1 + (b.1 - a.1) * k)
    };
    let mut out = Vec::with_capacity(points.len() + 2);
    for (i, &p) in points.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| points[j]).filter(|q| p.0 - q.0 <= gap);
        if p.0 < t0 {
            continue;
        }
        if p.0 > t1 {
            if let Some(q) = prev.filter(|q| q.0 <= t1) {
                if q.0 < t0 {
                    out.push(at(q, p, t0));
                }
                out.push(at(q, p, t1));
            }
            break;
        }
        if let Some(q) = prev.filter(|q| q.0 < t0) {
            out.push(at(q, p, t0));
        }
        out.push(p);
    }
    out
}

/// Rounded-down / rounded-up bounds with some headroom for a chart's value axis.
pub fn bounds(values: impl Iterator<Item = f64>, step: f64, min_span: f64) -> (f64, f64) {
    let (mut lo, mut hi) = (f64::MAX, f64::MIN);
    for x in values.filter(|x| x.is_finite()) {
        lo = lo.min(x);
        hi = hi.max(x);
    }
    if lo > hi {
        return (0.0, min_span.max(step));
    }
    let mut lo = (lo / step).floor() * step;
    let mut hi = (hi / step).ceil() * step;
    if hi - lo < min_span {
        let mid = (hi + lo) / 2.0;
        lo = ((mid - min_span / 2.0) / step).floor() * step;
        hi = lo + (min_span / step).ceil() * step;
    }
    (lo, hi)
}

/// Text boxes, focus and scrolling of one page.
pub struct Form<F: Copy + Eq + Hash> {
    pub inputs: HashMap<F, TextInput>,
    pub focus: Option<F>,
    pub scroll: i32,
    pub grab: Option<i32>,
    /// Pointer position (window coordinates), for chart read-outs.
    pub mouse: Option<(i32, i32)>,
    /// The read-outs as drawn (one per chart, in page order) and when they last moved.
    pub glides: Vec<Option<Glide>>,
    pub glide_at: Option<std::time::Instant>,
    /// A read-out is still moving: the window keeps repainting.
    pub gliding: bool,
    /// A message line drawn last was on its way in or out ([`El::Reveal`]).
    revealing: bool,
    /// Springs of the controls on this page, by a key made from the control's hit value:
    /// toggle knobs and segmented-control pill edges (Tor ui-design §5.2).
    springs: Vec<(String, TimedSpring)>,
    /// Hover amounts of the controls being pointed at or just left (Tor ui-design §5.2), by
    /// the same kind of key; an entry that has faded out is dropped.
    hovers: Vec<(String, Fade)>,
    /// Collapsible content opening or closing over 0.22 s (Tor ui-design §5.4), by key.
    folds: Vec<(String, Fade)>,
    /// The time to paint at; `None` is the wall clock (tests set it).
    pub clock: Option<std::time::Instant>,
    /// A setting reached through "find a setting": its row (content coordinates) and when
    /// the highlight started.
    pub highlight: Option<(Rect, std::time::Instant)>,
    /// A page animation of its own (a chart rearranging) runs until then.
    pub busy_until: Option<std::time::Instant>,
}

impl<F: Copy + Eq + Hash> Default for Form<F> {
    fn default() -> Self {
        Self {
            inputs: HashMap::new(),
            focus: None,
            scroll: 0,
            grab: None,
            mouse: None,
            glides: Vec::new(),
            glide_at: None,
            gliding: false,
            revealing: false,
            springs: Vec::new(),
            hovers: Vec::new(),
            folds: Vec::new(),
            clock: None,
            highlight: None,
            busy_until: None,
        }
    }
}

pub fn viewport(panel: Rect, dpi: u32) -> Rect {
    let top = scale(m::FIRST_CARD_Y, dpi) - scale(4, dpi);
    Rect::new(panel.x, top, panel.w, (panel.bottom() - top).max(0))
}

impl<F: Copy + Eq + Hash> Form<F> {
    /// The time to lay out and paint at.
    pub fn now(&self) -> std::time::Instant {
        self.clock.unwrap_or_else(std::time::Instant::now)
    }

    /// A control's value on a standard spring (slight overshoot) moving towards `target`
    /// (Tor ui-design §5.2). One seen for the first time is already at `target`.
    fn follow(&mut self, key: String, target: f32, now: std::time::Instant) -> f32 {
        let at = self.springs.iter().position(|(k, _)| *k == key);
        match at {
            Some(i) => {
                let sp = &mut self.springs[i].1;
                if sp.target() != target {
                    sp.set_target(target, now);
                }
                sp.value(now)
            }
            None => {
                let mut sp = TimedSpring::standard(target);
                sp.snap(target, now);
                self.springs.push((key, sp));
                target
            }
        }
    }

    /// Something on this page still moves (a chart read-out, a toggle or segment spring, a
    /// hover fade): the window keeps repainting.
    pub fn animating(&self, now: std::time::Instant) -> bool {
        self.gliding
            || self.revealing
            || self.busy_until.is_some_and(|t| now < t)
            || self.springs.iter().any(|(_, s)| s.animating(now))
            || self.hovers.iter().any(|(_, h)| h.animating(now))
            || self.folds.iter().any(|(_, f)| f.animating(now))
            || self
                .highlight
                .is_some_and(|(_, at)| now.saturating_duration_since(at).as_millis() < HIGHLIGHT_MS as u128)
    }

    /// Whether the page must still lay out the collapsible content `key`: it is open, or it
    /// is closing and not yet gone.
    pub fn fold_shown(&self, key: &str, open: bool) -> bool {
        let now = self.clock.unwrap_or_else(std::time::Instant::now);
        open || self
            .folds
            .iter()
            .find(|(k, _)| k == key)
            .is_some_and(|(_, f)| f.target() > 0.0 || f.value(now) > 0.001)
    }

    /// The progress of a fold now, without changing it (hit tests between paints).
    pub fn fold_value(&self, key: &str, open: bool) -> f32 {
        let now = self.clock.unwrap_or_else(std::time::Instant::now);
        match self.folds.iter().find(|(k, _)| k == key) {
            Some((_, f)) => f.value(now),
            None if open => 1.0,
            None => 0.0,
        }
    }

    /// Moves the fold `key` towards `open` (0.22 s ease-in-out) and returns its progress; one
    /// seen for the first time is settled.
    fn fold_update(&mut self, key: &str, open: bool, now: std::time::Instant) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        match self.folds.iter_mut().find(|(k, _)| k == key) {
            Some((_, f)) => {
                f.set(target, now);
                f.value(now)
            }
            None => {
                self.folds
                    .push((key.to_string(), Fade::settled_ms(target, nlm_fluent::anim::FOLD_MS)));
                target
            }
        }
    }

    /// The hover amount 0..=1 of a control (Tor ui-design §5.2): `on` while the pointer is on
    /// it; it eases over 120 ms in and out, so the control left fades out while the new one
    /// fades in. `key` is only built when needed.
    fn hover_amount(&mut self, key: impl FnOnce() -> String, on: bool, now: std::time::Instant) -> f32 {
        if !on && self.hovers.is_empty() {
            return 0.0;
        }
        let key = key();
        let target = if on { 1.0 } else { 0.0 };
        match self.hovers.iter().position(|(k, _)| *k == key) {
            Some(i) => {
                let fade = &mut self.hovers[i].1;
                fade.set(target, now);
                fade.value(now)
            }
            None if on => {
                let mut fade = Fade::settled(0.0);
                fade.set(1.0, now);
                let v = fade.value(now);
                self.hovers.push((key, fade));
                v
            }
            None => 0.0,
        }
    }

    pub fn text(&self, f: F) -> String {
        self.inputs.get(&f).map(|t| t.text().to_string()).unwrap_or_default()
    }

    pub fn set(&mut self, f: F, value: &str, max: usize, accept: fn(char) -> bool, masked: bool) {
        let mut t = TextInput::new(value, max, accept);
        t.masked = masked;
        if let Some(old) = self.inputs.get(&f) {
            t.default = old.default.clone();
        }
        self.inputs.insert(f, t);
    }

    /// What the box's clear button restores (doc §8.5).
    pub fn set_default(&mut self, f: F, value: &str) {
        if let Some(t) = self.inputs.get_mut(&f) {
            t.default = value.to_string();
        }
    }

    /// Replaces a box's text unless it is being edited.
    pub fn refresh(&mut self, f: F, value: &str) {
        if self.focus != Some(f) {
            if let Some(t) = self.inputs.get_mut(&f) {
                t.set_text(value);
            }
        }
    }

    pub fn blur(&mut self) -> Option<F> {
        self.focus.take()
    }

    fn bar(&self, panel: Rect, dpi: u32, height: i32) -> ScrollBar {
        let vp = viewport(panel, dpi);
        let s = |v| scale(v, dpi);
        ScrollBar {
            track: Rect::new(
                panel.right() - s(m::SCROLLBAR_W) - s(6),
                vp.y + s(4),
                s(m::SCROLLBAR_W) - s(2),
                vp.h - s(8),
            ),
            content: (height - vp.bottom()).max(0) + vp.h,
            view: vp.h,
        }
    }

    pub fn max_scroll(panel: Rect, dpi: u32, height: i32) -> i32 {
        (height - viewport(panel, dpi).bottom()).max(0)
    }

    pub fn wheel(&mut self, delta: i32, panel: Rect, dpi: u32, height: i32) -> bool {
        let before = self.scroll;
        self.scroll = (self.scroll - delta * scale(48, dpi) / 120).clamp(0, Self::max_scroll(panel, dpi, height));
        before != self.scroll
    }

    pub fn scroll_press(&mut self, y: i32, panel: Rect, dpi: u32, height: i32) -> bool {
        self.focus = None;
        let (off, grab) = self.bar(panel, dpi, height).press(y, self.scroll, dpi);
        self.scroll = off;
        self.grab = Some(grab);
        true
    }

    pub fn scroll_drag(&mut self, y: i32, panel: Rect, dpi: u32, height: i32) -> bool {
        let Some(g) = self.grab else { return false };
        let before = self.scroll;
        self.scroll = self.bar(panel, dpi, height).offset_at(y - g, dpi);
        before != self.scroll
    }

    pub fn clamp_scroll(&mut self, panel: Rect, dpi: u32, height: i32) {
        self.scroll = self.scroll.clamp(0, Self::max_scroll(panel, dpi, height));
    }

    /// Element under (x, y): Some(Ok(hit)) a button / toggle, Some(Err(field)) a box, or the
    /// scrollbar (`scrollbar` = true).
    pub fn hit<H: Copy>(&self, els: &[El<H, F>], x: i32, y: i32, panel: Rect, dpi: u32, height: i32) -> Hit<H, F> {
        if !viewport(panel, dpi).contains(x, y) {
            return Hit::Outside;
        }
        let bar = self.bar(panel, dpi, height);
        if bar.needed() && bar.hit_area(dpi).contains(x, y) {
            return Hit::Scrollbar;
        }
        let y = y + self.scroll;
        let grow = scale(4, dpi);
        // An open menu takes every press: an item, or (outside it) just closing.
        for e in els.iter().rev() {
            if let El::Menu(fl, acts) = e {
                return match fl.item_at(x, y, dpi).and_then(|i| acts.get(i)) {
                    Some(h) => Hit::Do(*h),
                    None => Hit::Area,
                };
            }
        }
        for e in hittable(els, x, y).rev() {
            match e {
                El::Row(r, h, true) if r.contains(x, y) => return Hit::Do(*h),
                El::Zone(r, h) if r.contains(x, y) => return Hit::Do(*h),
                El::Segments(_, segs, true) => {
                    if let Some(g) = segs.iter().find(|g| g.enabled && g.rect.contains(x, y)) {
                        return Hit::Do(g.hit);
                    }
                }
                El::Trigger(r, h, _, _) if r.contains(x, y) => return Hit::Do(*h),
                El::Input(r, f, _) if r.contains(x, y) => {
                    let masked = self.inputs.get(f).is_some_and(|t| t.masked);
                    if masked && TextInput::eye_rect(*r, dpi).contains(x, y) {
                        return Hit::Reveal(*f);
                    }
                    return Hit::Input(*f);
                }
                El::Button(r, h, _, _, true)
                | El::Subtle(r, h, _, true)
                | El::Icon(r, h, _, _, true)
                | El::Admin(r, h, _, true)
                | El::Confirm(r, h, _, _, true)
                    if r.contains(x, y) =>
                {
                    return Hit::Do(*h)
                }
                El::Danger(r, h, _, true, _) if r.contains(x, y) => return Hit::Do(*h),
                El::Toggle(r, h, _, true) if r.inflate(grow).contains(x, y) => return Hit::Do(*h),
                _ => {}
            }
        }
        Hit::Area
    }

    pub fn pointer_down<H>(
        &mut self,
        els: &[El<H, F>],
        field: Option<F>,
        x: i32,
        shift: bool,
        dpi: u32,
        m: &dyn Measure,
    ) -> bool {
        match field {
            Some(f) => {
                self.focus = Some(f);
                let r = els.iter().find_map(|e| match e {
                    El::Input(r, g, _) if *g == f => Some(*r),
                    _ => None,
                });
                if let (Some(r), Some(t)) = (r, self.inputs.get_mut(&f)) {
                    t.click(x, r, shift, dpi, m);
                }
                true
            }
            None => self.focus.take().is_some(),
        }
    }

    pub fn drag<H>(&mut self, els: &[El<H, F>], f: F, x: i32, dpi: u32, m: &dyn Measure) -> bool {
        if self.focus != Some(f) {
            return false;
        }
        let r = els.iter().find_map(|e| match e {
            El::Input(r, g, _) if *g == f => Some(*r),
            _ => None,
        });
        if let (Some(r), Some(t)) = (r, self.inputs.get_mut(&f)) {
            t.click(x, r, true, dpi, m);
        }
        true
    }

    /// Keys for the focused box; Tab moves through `order`. Returns (reply, Some(field) when
    /// the field was left with Enter / Tab).
    pub fn key(&mut self, k: &Key, order: &[F]) -> (KeyReply, Option<F>) {
        let done = KeyReply {
            repaint: true,
            clipboard: None,
        };
        let Some(f) = self.focus else {
            return (KeyReply::default(), None);
        };
        let Some(t) = self.inputs.get_mut(&f) else {
            return (KeyReply::default(), None);
        };
        match t.key(k) {
            Edit::Ignored => {
                if let Key::Tab { shift } = k {
                    if let Some(i) = order.iter().position(|x| *x == f) {
                        let n = order.len();
                        let j = if *shift { (i + n - 1) % n } else { (i + 1) % n };
                        self.focus = Some(order[j]);
                        if let Some(t) = self.inputs.get_mut(&order[j]) {
                            t.key(&Key::SelectAll);
                        }
                    }
                    return (done, Some(f));
                }
                (done, None)
            }
            Edit::Submit => {
                self.focus = None;
                (done, Some(f))
            }
            Edit::Cancel => {
                self.focus = None;
                (done, None)
            }
            Edit::Clipboard(text, _) => (
                KeyReply {
                    repaint: true,
                    clipboard: Some(text),
                },
                None,
            ),
            Edit::Moved | Edit::Changed => (done, None),
        }
    }

    /// Paints the elements, scrolled and clipped to the page, then the scrollbar.
    #[allow(clippy::too_many_arguments)]
    pub fn paint<H: Copy + PartialEq + std::fmt::Debug>(
        &mut self,
        els: Vec<El<H, F>>,
        out: &mut Frame,
        panel: Rect,
        height: i32,
        t: &Theme,
        dpi: u32,
        m: &dyn Measure,
        hover: Option<Hit<H, F>>,
        pressed: Option<Hit<H, F>>,
        placeholder: &dyn Fn(F, &'static str) -> &'static str,
    ) {
        self.revealing = false; // The page or its dialog says so again.
        let f = self.draw(els, t, dpi, m, hover, pressed, placeholder);
        let mut f = f;
        if let Some((r, at)) = self.highlight {
            let a = highlight_alpha(at, self.clock.unwrap_or_else(std::time::Instant::now));
            if a > 0.0 {
                let r = Rect::new(
                    r.x - scale(10, dpi),
                    r.y - scale(2, dpi),
                    r.w + 2 * scale(10, dpi),
                    r.h + 2 * scale(2, dpi),
                );
                f.round_rect(r, scale(4, dpi) as f32, t.accent.base, a, None);
            } else {
                self.highlight = None;
            }
        }
        f.translate(0, -self.scroll);
        out.append_clipped(f, viewport(panel, dpi));
        let active = self.grab.is_some() || matches!(hover, Some(Hit::Scrollbar));
        self.bar(panel, dpi, height).paint(out, self.scroll, active, t, dpi);
    }

    /// Paints a dialog's elements (window coordinates, no scrolling) over a dimmed page.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_modal<H: Copy + PartialEq + std::fmt::Debug>(
        &mut self,
        els: Vec<El<H, F>>,
        out: &mut Frame,
        panel: Rect,
        t: &Theme,
        dpi: u32,
        m: &dyn Measure,
        hover: Option<Hit<H, F>>,
        pressed: Option<Hit<H, F>>,
        placeholder: &dyn Fn(F, &'static str) -> &'static str,
    ) {
        let from = out.ops.len();
        widgets::scrim(out, panel, t);
        out.overlay = Some((from, out.ops.len()));
        let saved = self.scroll;
        self.scroll = 0;
        let f = self.draw(els, t, dpi, m, hover, pressed, placeholder);
        self.scroll = saved;
        out.append(f);
    }

    /// The elements in content coordinates.
    #[allow(clippy::too_many_arguments)]
    fn draw<H: Copy + PartialEq + std::fmt::Debug>(
        &mut self,
        els: Vec<El<H, F>>,
        t: &Theme,
        dpi: u32,
        m: &dyn Measure,
        hover: Option<Hit<H, F>>,
        pressed: Option<Hit<H, F>>,
        placeholder: &dyn Fn(F, &'static str) -> &'static str,
    ) -> Frame {
        let s = |v| scale(v, dpi);
        let mut f = Frame::default();
        let clock = self.clock.unwrap_or_else(std::time::Instant::now);
        // Collapsible content: advance each fold, then lay its progress out.
        let mut els = els;
        let folds: Vec<(String, f32)> = els
            .iter()
            .filter_map(|e| match e {
                El::Fold(_, key, open, _) => Some((key.clone(), *open)),
                _ => None,
            })
            .map(|(key, open)| {
                let t = self.fold_update(&key, open, clock);
                (key, t)
            })
            .collect();
        apply_folds(&mut els, &|key, _| {
            folds.iter().find(|(k, _)| k == key).map_or(1.0, |(_, t)| *t)
        });
        // Frames of the folds being drawn: (outer frame, clip, opacity).
        let mut fold_stack: Vec<(Frame, Rect, f32)> = Vec::new();
        let state = |h: H, possible: bool| {
            if !possible {
                Interaction::Disabled
            } else if pressed.as_ref().is_some_and(|p| matches!(p, Hit::Do(x) if *x == h)) {
                Interaction::Pressed
            } else if hover.as_ref().is_some_and(|p| matches!(p, Hit::Do(x) if *x == h)) {
                Interaction::Hover
            } else {
                Interaction::Normal
            }
        };
        let mut boxes = Vec::new();
        let mut probes: Vec<Probe> = Vec::new();
        let mut menus: Vec<nlm_fluent::flyout::Flyout> = Vec::new();
        let mut tips: Vec<(Rect, String)> = Vec::new();
        for e in els {
            match e {
                El::Zone(..) => {}
                El::Fold(clip, _, _, t) => fold_stack.push((std::mem::take(&mut f), clip, fold_alpha(t))),
                El::Reveal(clip, k, moving) => {
                    self.revealing |= moving;
                    fold_stack.push((std::mem::take(&mut f), clip, k));
                }
                El::FoldEnd(_) => {
                    if let Some((outer, clip, k)) = fold_stack.pop() {
                        let mut inner = std::mem::replace(&mut f, outer);
                        // Not drawn once closed.
                        if k > 0.001 {
                            inner.fade(k);
                            f.append_clipped(inner, clip);
                        }
                    }
                }
                El::Chevron(r, key, open) => {
                    let p = self.follow(format!("chevron {key}"), if open { 1.0 } else { 0.0 }, clock);
                    let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
                    widgets::morph_chevron(&mut f, cx, cy, p, 4.0, t.text_secondary, dpi);
                }
                El::Segments(outer, segs, enabled) => {
                    f.round_rect(outer, s(7) as f32, t.btn_bg, 1.0, None);
                    // The pill: its left and right edges each follow a standard spring, so it
                    // stretches while it moves (Tor ui-design §6.2).
                    let mut pill: Option<(f32, f32)> = None;
                    if let (Some(sel), Some(first)) = (segs.iter().find(|g| g.selected), segs.first()) {
                        let key = format!("segments {:?}", first.hit);
                        // Kept inside the outer shape while the springs overshoot.
                        let (lo, hi) = ((outer.x + s(2)) as f32, (outer.right() - s(2)) as f32);
                        let l = self.follow(format!("{key} l"), sel.rect.x as f32, clock).clamp(lo, hi);
                        let r = self
                            .follow(format!("{key} r"), sel.rect.right() as f32, clock)
                            .clamp(lo, hi);
                        let r = r.max(l + 1.0);
                        pill = Some((l, r));
                        f.round_rect(
                            Rect::new(l.round() as i32, sel.rect.y, (r - l).round() as i32, sel.rect.h),
                            s(m::RADIUS_BUTTON) as f32,
                            t.accent.base,
                            if enabled { 1.0 } else { 0.4 },
                            None,
                        );
                    }
                    for g in &segs {
                        let st = state(g.hit, enabled && g.enabled);
                        let hot = self.hover_amount(
                            || format!("hover {:?}", g.hit),
                            widgets::hover_of(st) > 0.0 && !g.selected,
                            clock,
                        );
                        if hot > 0.0 {
                            f.round_rect(g.rect, s(m::RADIUS_BUTTON) as f32, t.btn_hover_bg, hot, None);
                        }
                        // Text turns white as the pill covers the segment.
                        let covered = pill.map_or(0.0, |(l, r)| {
                            let overlap = (r.min(g.rect.right() as f32) - l.max(g.rect.x as f32)).max(0.0);
                            (overlap / g.rect.w.max(1) as f32).clamp(0.0, 1.0)
                        });
                        let fg = if enabled && g.enabled {
                            nlm_fluent::color::lerp(t.text_primary, t.accent.on_accent(), covered)
                        } else {
                            t.text_disabled
                        };
                        f.text(g.rect, g.label.clone(), Font::Body, fg, Align::Center);
                        if st == Interaction::Pressed {
                            widgets::press_overlay(&mut f, g.rect, t, dpi);
                        }
                    }
                }
                El::Card(r) => widgets::card(&mut f, r, t, dpi),
                El::Text(r, text, font, tone) => f.text(r, text, font, color(t, tone), Align::Left),
                El::Para(r, text, font, tone) => f.paragraph(r, text, font, color(t, tone)),
                El::Button(r, h, label, primary, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    widgets::button_with(&mut f, r, &label, primary, st, amt, t, dpi)
                }
                El::Subtle(r, h, label, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    widgets::subtle_button_with(&mut f, r, &label, st, amt, t, dpi)
                }
                El::Icon(r, h, glyph, tip, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    widgets::icon_button_with(&mut f, r, glyph, st, amt, t, dpi);
                    if st == Interaction::Hover {
                        tips.push((r, tip));
                    }
                }
                El::Confirm(r, h, label, admin, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    if admin {
                        widgets::admin_button_ex(&mut f, r, &label, true, st, amt, t, dpi, m)
                    } else {
                        widgets::button_with(&mut f, r, &label, true, st, amt, t, dpi)
                    }
                }
                El::Admin(r, h, label, enabled) => {
                    let st = state(h, enabled);
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    widgets::admin_button_with(&mut f, r, &label, st, amt, t, dpi, m)
                }
                El::Clip(r) => f.clip(r),
                El::Toggle(r, h, on, enabled) => {
                    let hovered = hover.as_ref().is_some_and(|p| matches!(p, Hit::Do(x) if *x == h));
                    let amt = self.hover_amount(|| format!("hover {h:?}"), hovered && enabled, clock);
                    // The knob follows a spring (Tor ui-design §6.1).
                    let progress = self.follow(format!("toggle {h:?}"), if on { 1.0 } else { 0.0 }, clock);
                    widgets::toggle_with(&mut f, r, progress, amt, !enabled, t, dpi);
                    if state(h, enabled) == Interaction::Pressed {
                        // The mask follows the pill-shaped track (Tor ui-design §5.3).
                        let (color, alpha) = t.pressed_overlay();
                        f.round_rect(r, s(m::TOGGLE_H) as f32 / 2.0, color, alpha, None);
                    }
                }
                El::Input(r, field, ph) => boxes.push((r, field, ph)),
                El::Fill(r, tone, alpha) => f.round_rect(r, s(2) as f32, color(t, tone), alpha, None),
                El::Line(points, w, tone) => f.stroke(points, w, color(t, tone), 1.0),
                El::Center(r, text, font, tone) => f.text(r, text, font, color(t, tone), Align::Center),
                El::Right(r, text, font, tone) => f.text(r, text, font, color(t, tone), Align::Right),
                El::Dot(x, y, r, tone, a) => f.circle(x, y, r, color(t, tone), a),
                El::Halo(x, y, r) => f.circle(x, y, r, t.card_bg, 1.0),
                El::Seam(r) => f.rect(r, t.win_bg, 1.0),
                El::Row(r, h, enabled) => {
                    let st = state(h, enabled);
                    // Pressed looks like hovered, plus the press mask (Tor ui-design §5.3).
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    if amt > 0.0 {
                        f.round_rect(r, s(6) as f32, t.btn_hover_bg, amt, None);
                    }
                    if st == Interaction::Pressed {
                        widgets::press_overlay(&mut f, r, t, dpi);
                    }
                }
                El::Glyph(r, c, px, tone) => f.glyph(r, c, px, color(t, tone)),
                El::Trigger(r, h, label, open) => {
                    let st = state(h, true);
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    // The chevron morphs v ↔ ^ on a standard spring (Tor ui-design §5.4).
                    let chevron = self.follow(format!("chevron {h:?}"), if open { 1.0 } else { 0.0 }, clock);
                    nlm_fluent::flyout::trigger_with(&mut f, r, &label, st, open, amt, chevron, t, dpi)
                }
                El::Probe(p) => probes.push(*p),
                El::Danger(r, h, label, enabled, armed) => {
                    let st = state(h, enabled);
                    let base = t.status_err;
                    let amt = self.hover_amount(|| format!("hover {h:?}"), widgets::hover_of(st) > 0.0, clock);
                    let fill = nlm_fluent::color::lerp(base, nlm_fluent::color::lerp(base, 0xFFFFFF, 0.14), amt);
                    let alpha = if enabled {
                        if armed {
                            1.0
                        } else {
                            0.85
                        }
                    } else {
                        0.35
                    };
                    f.round_rect(
                        r,
                        s(4) as f32,
                        fill,
                        alpha,
                        if armed { Some((0xFFFFFF, 1.0)) } else { None },
                    );
                    f.text(r, label, Font::Body, 0xFFFFFF, Align::Center);
                    if st == Interaction::Pressed {
                        widgets::press_overlay(&mut f, r, t, dpi);
                    }
                }
                El::Dialog(r) => widgets::dialog_box(&mut f, r, t, dpi),
                El::Menu(fl, _) => menus.push(*fl),
            }
        }
        for (r, field, ph) in boxes {
            let focused = self.focus == Some(field);
            let hovered = matches!(hover, Some(Hit::Input(x)) | Some(Hit::Reveal(x)) if x == field);
            if let Some(ti) = self.inputs.get_mut(&field) {
                ti.paint(&mut f, r, focused, hovered, false, placeholder(field, ph), t, dpi, m);
            }
        }
        // Chart read-out under the pointer.
        {
            let now = std::time::Instant::now();
            let dt = self
                .glide_at
                .map(|a| now.duration_since(a).as_secs_f32().min(0.1))
                .unwrap_or(1.0);
            self.glide_at = Some(now);
            // About 90 % of the way in 0.13 s.
            let k = 1.0 - (-dt * 18.0).exp();
            let pointer = self.mouse.map(|(mx, my)| (mx, my + self.scroll));
            // The group the pointer is in: its charts all show that moment.
            let group = pointer.and_then(|(mx, my)| {
                probes
                    .iter()
                    .find(|p| p.group != 0 && p.nearest(mx, my).is_some())
                    .map(|p| p.group)
            });
            self.glides.resize(probes.len(), None);
            let mut moving = false;
            for (i, p) in probes.iter().enumerate() {
                let pt = pointer.and_then(|(mx, my)| match group {
                    Some(g) if p.group == g => p.nearest_x(mx),
                    _ => p.nearest(mx, my),
                });
                let Some(pt) = pt else {
                    self.glides[i] = None;
                    continue;
                };
                // Events only on the chart under the pointer (linked charts show values).
                let events = pointer.is_some_and(|(mx, my)| p.area.inflate(4).contains(mx, my));
                let target = probe_target(p, pt, events, dpi, m);
                let cur = self.glides[i].get_or_insert_with(|| target.clone());
                moving |= glide(cur, &target, k);
                let cur = cur.clone();
                paint_probe(&mut f, p, pt, events, &cur, t, dpi, m);
            }
            self.gliding = moving;
        }
        for (r, tip) in tips {
            widgets::tooltip(&mut f, r, &tip, t, dpi, m);
        }
        // Menus last, above everything.
        for mut fl in menus {
            fl.hover = self.mouse.and_then(|(mx, my)| fl.item_at(mx, my + self.scroll, dpi));
            fl.paint(
                &mut f,
                t,
                dpi,
                std::time::Instant::now() + std::time::Duration::from_secs(1),
            );
        }
        // Controls that have faded out need no entry.
        self.hovers.retain(|(_, h)| h.target() > 0.0 || h.animating(clock));
        f
    }

    /// Element under (x, y) in a dialog (window coordinates); outside the dialog: Area.
    pub fn hit_fixed<H: Copy>(&self, els: &[El<H, F>], x: i32, y: i32, dpi: u32) -> Hit<H, F> {
        let grow = scale(4, dpi);
        for e in hittable(els, x, y).rev() {
            match e {
                El::Input(r, f, _) if r.contains(x, y) => {
                    let masked = self.inputs.get(f).is_some_and(|t| t.masked);
                    if masked && TextInput::eye_rect(*r, dpi).contains(x, y) {
                        return Hit::Reveal(*f);
                    }
                    return Hit::Input(*f);
                }
                El::Button(r, h, _, _, true)
                | El::Subtle(r, h, _, true)
                | El::Icon(r, h, _, _, true)
                | El::Admin(r, h, _, true)
                | El::Confirm(r, h, _, _, true)
                    if r.contains(x, y) =>
                {
                    return Hit::Do(*h)
                }
                El::Danger(r, h, _, true, _) if r.contains(x, y) => return Hit::Do(*h),
                El::Toggle(r, h, _, true) if r.inflate(grow).contains(x, y) => return Hit::Do(*h),
                El::Row(r, h, true) if r.contains(x, y) => return Hit::Do(*h),
                El::Segments(_, segs, true) => {
                    if let Some(g) = segs.iter().find(|g| g.enabled && g.rect.contains(x, y)) {
                        return Hit::Do(g.hit);
                    }
                }
                _ => {}
            }
        }
        Hit::Area
    }
}

/// The elements that can be under (x, y): of a message line on its way in or out
/// ([`El::Reveal`]) only what is seen there.
fn hittable<H, F>(els: &[El<H, F>], x: i32, y: i32) -> impl DoubleEndedIterator<Item = &El<H, F>> {
    let mut seen = true;
    let v: Vec<&El<H, F>> = els
        .iter()
        .filter(|e| {
            match e {
                El::Reveal(clip, ..) => seen = clip.contains(x, y),
                El::FoldEnd(_) => seen = true,
                _ => {}
            }
            seen
        })
        .collect();
    v.into_iter()
}

/// A dialog box (doc §10): centred in the page, title, then the content laid out by the
/// caller from the returned y; finish with [`end_dialog`].
pub fn begin_dialog<H, F>(v: &mut Vec<El<H, F>>, panel: Rect, w: i32, title: &str, dpi: u32) -> (Rect, i32) {
    let s = |n| scale(n, dpi);
    let w = w.min(panel.w - s(48));
    let x = panel.x + (panel.w - w) / 2;
    let r = Rect::new(x, 0, w, 0);
    v.push(El::Dialog(r));
    v.push(El::Text(
        Rect::new(x + s(24), s(24), w - s(48), s(28)),
        title.into(),
        Font::Section,
        Tone::Primary,
    ));
    (r, s(66))
}

/// Sets the dialog's height (content up to `bottom`, then the button bar) and centres it
/// vertically; returns the y offset that was applied to every element.
pub fn end_dialog<H, F>(v: &mut [El<H, F>], panel: Rect, bottom: i32, dpi: u32) {
    let s = |n| scale(n, dpi);
    let h = bottom + s(24);
    let top = panel.y + ((panel.h - h) / 2).max(s(16));
    for e in v.iter_mut() {
        e.shift(top);
    }
    if let Some(El::Dialog(r)) = v.first_mut() {
        r.y = top;
        r.h = h;
    }
}

impl<H, F> El<H, F> {
    /// Moves the element down by `dy`.
    pub fn shift(&mut self, dy: i32) {
        let mv = |r: &mut Rect| r.y += dy;
        match self {
            El::Card(r)
            | El::Text(r, ..)
            | El::Para(r, ..)
            | El::Button(r, ..)
            | El::Subtle(r, ..)
            | El::Icon(r, ..)
            | El::Admin(r, ..)
            | El::Confirm(r, ..)
            | El::Toggle(r, ..)
            | El::Input(r, ..)
            | El::Fill(r, ..)
            | El::Center(r, ..)
            | El::Right(r, ..)
            | El::Seam(r)
            | El::Row(r, ..)
            | El::Glyph(r, ..)
            | El::Trigger(r, ..)
            | El::Zone(r, ..)
            | El::Chevron(r, ..)
            | El::Fold(r, ..)
            | El::Reveal(r, ..)
            | El::Danger(r, ..) => mv(r),
            El::FoldEnd(y) => *y += dy,
            El::Dialog(_) | El::Clip(None) => {}
            El::Segments(r, segs, _) => {
                mv(r);
                segs.iter_mut().for_each(|g| g.rect.y += dy);
            }
            El::Clip(Some(r)) => mv(r),
            El::Line(pts, ..) => pts.iter_mut().for_each(|p| p.1 += dy as f32),
            El::Dot(_, y, ..) | El::Halo(_, y, _) => *y += dy as f32,
            El::Probe(p) => {
                p.area.y += dy;
                for pt in &mut p.points {
                    pt.values.iter_mut().for_each(|v| v.0 += dy as f32);
                }
            }
            El::Menu(..) => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit<H, F> {
    Outside,
    Area,
    Scrollbar,
    Do(H),
    Input(F),
    Reveal(F),
}

/// The read-out: a vertical line at the sample, a dot per value, and a box with the time
/// and the values next to the pointer (left of it near the right edge).
fn probe_box(lines: &[(String, Tone)], title: &str, dpi: u32, m: &dyn Measure) -> (i32, i32) {
    let s = |v| scale(v, dpi);
    let w = lines
        .iter()
        .map(|v| m.text_width(&v.0, Font::Caption))
        .chain(std::iter::once(m.text_width(title, Font::Caption)))
        .max()
        .unwrap_or(0)
        + s(24);
    (w, s(12) + (lines.len() as i32 + 1) * s(20))
}

/// Where the read-out of `pt` belongs: the line, the box (right of the line, left of it near
/// the right edge) and the dots.
fn probe_target(p: &Probe, pt: &ProbePoint, events: bool, dpi: u32, m: &dyn Measure) -> Glide {
    let s = |v| scale(v, dpi);
    let x = pt.x.round() as i32;
    let (w, h) = probe_box(&readout_lines(pt, events), &pt.title, dpi, m);
    let mut bx = x + s(14);
    if bx + w > p.area.right() {
        bx = x - s(14) - w;
    }
    let by = (p.area.y + p.area.h / 2 - h / 2).max(p.area.y);
    Glide {
        x: pt.x,
        bx: bx as f32,
        by: by as f32,
        ys: pt.values.iter().map(|v| v.0).collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_probe(
    f: &mut Frame,
    p: &Probe,
    pt: &ProbePoint,
    events: bool,
    at: &Glide,
    t: &Theme,
    dpi: u32,
    m: &dyn Measure,
) {
    let s = |v| scale(v, dpi);
    let x = at.x.round() as i32;
    f.rect(Rect::new(x, p.area.y, 1.max(s(1)), p.area.h), t.text_secondary, 0.8);
    for ((_, _, tone), y) in pt.values.iter().zip(&at.ys) {
        f.circle(at.x, *y, s(5) as f32, t.card_bg, 1.0);
        f.circle(at.x, *y, s(4) as f32, color(t, *tone), 1.0);
    }
    let lines = readout_lines(pt, events);
    let (w, h) = probe_box(&lines, &pt.title, dpi, m);
    let r = Rect::new(at.bx.round() as i32, at.by.round() as i32, w, h);
    f.round_rect(r, s(6) as f32, t.card_bg, 0.96, Some((t.btn_border, 1.0)));
    f.text(
        Rect::new(r.x + s(12), r.y + s(6), w - s(16), s(20)),
        pt.title.clone(),
        Font::Caption,
        t.text_secondary,
        Align::Left,
    );
    for (i, (text, tone)) in lines.into_iter().enumerate() {
        f.text(
            Rect::new(r.x + s(12), r.y + s(6) + (i as i32 + 1) * s(20), w - s(16), s(20)),
            text,
            Font::Caption,
            if tone == Tone::Secondary {
                t.text_primary
            } else {
                color(t, tone)
            },
            Align::Left,
        );
    }
}

/// "1 天 3 小時" style durations.
pub fn duration(l: crate::text::Lang, secs: u64) -> String {
    let (d, h, mi) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match l {
        crate::text::Lang::Zh if d > 0 => format!("{d} 天 {h} 小時"),
        crate::text::Lang::Zh if h > 0 => format!("{h} 小時 {mi} 分"),
        crate::text::Lang::Zh => format!("{mi} 分 {} 秒", secs % 60),
        crate::text::Lang::En if d > 0 => format!("{d} d {h} h"),
        crate::text::Lang::En if h > 0 => format!("{h} h {mi} min"),
        crate::text::Lang::En => format!("{mi} min {} s", secs % 60),
        crate::text::Lang::Ja if d > 0 => format!("{d} 日 {h} 時間"),
        crate::text::Lang::Ja if h > 0 => format!("{h} 時間 {mi} 分"),
        crate::text::Lang::Ja => format!("{mi} 分 {} 秒", secs % 60),
    }
}

/// Width of a button for its label.
pub fn bw(m: &dyn Measure, text: &str, dpi: u32) -> i32 {
    m.text_width(text, Font::Body) + scale(28, dpi)
}

/// Where a switch goes in a row ending at `row_right`, centred on `cy`: 40 × 20, its right
/// end 30 px in, so its centre is 50 px in (Tor ui-design §6.1).
pub fn toggle_rect(row_right: i32, cy: i32, dpi: u32) -> Rect {
    let s = |n| scale(n, dpi);
    Rect::new(
        row_right - s(30) - s(m::TOGGLE_W),
        cy - s(m::TOGGLE_H) / 2,
        s(m::TOGGLE_W),
        s(m::TOGGLE_H),
    )
}

/// A row-end button (Tor ui-design §6.5 `fluent_right_flat_button`, e.g. 編輯 / 管理): a
/// flat text button ([`El::Subtle`]) 28 high, centred on the row's switch axis 50 px from
/// `row_right` (moved left when it is wider than 100), centred on `cy`.
pub fn row_end_rect(row_right: i32, cy: i32, label: &str, dpi: u32, ms: &dyn Measure) -> Rect {
    let s = |n| scale(n, dpi);
    let w = widgets::flat_button_width(label, false, Font::Body, dpi, ms);
    let right = row_right - (s(50) - w / 2).max(0);
    Rect::new(right - w, cy - s(m::FLAT_BUTTON_H) / 2, w, s(m::FLAT_BUTTON_H))
}

/// Width of a flat text button (Tor ui-design §6.5): max(54, text + 20).
pub fn flat_w(ms: &dyn Measure, label: &str, dpi: u32) -> i32 {
    widgets::flat_button_width(label, false, Font::Body, dpi, ms)
}

/// A dialog's bottom row (Tor ui-design §6.5): the confirm button (primary, with the shield
/// when `admin`) on the left and Cancel (standard) on its right, the same width (at least
/// 120), 30 high, 8 apart, centred in `x .. x + cw`. Returns (confirm, cancel).
#[allow(clippy::too_many_arguments)]
pub fn dialog_buttons<H, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    cw: i32,
    confirm: (H, &str, bool, bool),
    cancel: (H, &str, bool),
    dpi: u32,
    ms: &dyn Measure,
) -> (Rect, Rect) {
    let s = |n| scale(n, dpi);
    let (ch, clabel, admin, cen) = confirm;
    let cw_confirm = if admin {
        widgets::admin_button_width(clabel, dpi, ms)
    } else {
        ms.text_width(clabel, Font::Body) + s(24)
    };
    let w = cw_confirm.max(ms.text_width(cancel.1, Font::Body) + s(24)).max(s(120));
    let bx = x + (cw - 2 * w - s(8)) / 2;
    let a = Rect::new(bx, y, w, s(m::BUTTON_H));
    let b = Rect::new(a.right() + s(8), y, w, s(m::BUTTON_H));
    v.push(El::Confirm(a, ch, clabel.into(), admin, cen));
    v.push(El::Button(b, cancel.0, cancel.1.into(), false, cancel.2));
    (a, b)
}

/// The elements of a page and its content height.
pub type Built<H, F> = (Vec<El<H, F>>, i32);

/// A page built from [`El`]s with a [`Form`]: the control center routes input through these.
pub trait FormPage {
    type H: Copy + PartialEq + std::fmt::Debug;
    type F: Copy + Eq + Hash + std::fmt::Debug;

    fn form(&self) -> &Form<Self::F>;
    fn form_mut(&mut self) -> &mut Form<Self::F>;
    fn build(&self, panel: Rect, dpi: u32, m: &dyn Measure) -> Built<Self::H, Self::F>;
    fn click(&mut self, h: Self::H);
    /// Tab order of the boxes now shown.
    fn order(&self) -> Vec<Self::F>;
    fn placeholder(&self, _f: Self::F, ph: &'static str) -> &'static str {
        ph
    }

    /// A dialog over the page (window coordinates), e.g. a settings card being edited.
    fn modal(&self, _panel: Rect, _dpi: u32, _m: &dyn Measure) -> Option<Vec<El<Self::H, Self::F>>> {
        None
    }

    /// The pointer moved: remembered for chart read-outs and menus; true when the page
    /// should be repainted for it.
    fn page_pointer(&mut self, x: i32, y: i32, panel: Rect, dpi: u32, m: &dyn Measure) -> bool {
        let before = self.form().mouse;
        self.form_mut().mouse = Some((x, y));
        let (els, _) = self.build(panel, dpi, m);
        let scroll = self.form().scroll;
        let inside = |p: Option<(i32, i32)>| {
            p.is_some_and(|(x, y)| {
                els.iter().any(|e| match e {
                    El::Probe(pr) => pr.area.inflate(4).contains(x, y + scroll),
                    El::Menu(..) => true,
                    _ => false,
                })
            })
        };
        inside(Some((x, y))) || inside(before)
    }

    fn page_hit(&self, x: i32, y: i32, panel: Rect, dpi: u32, m: &dyn Measure) -> Option<Hit<Self::H, Self::F>> {
        if let Some(els) = self.modal(panel, dpi, m) {
            return Some(self.form().hit_fixed(&els, x, y, dpi));
        }
        let (mut els, h) = self.build(panel, dpi, m);
        let form = self.form();
        apply_folds(&mut els, &|key, open| form.fold_value(key, open));
        match self.form().hit(&els, x, y, panel, dpi, h) {
            Hit::Outside => None,
            other => Some(other),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn page_down(
        &mut self,
        hit: Option<Hit<Self::H, Self::F>>,
        x: i32,
        y: i32,
        shift: bool,
        panel: Rect,
        dpi: u32,
        m: &dyn Measure,
    ) -> bool {
        if let Some(els) = self.modal(panel, dpi, m) {
            return match hit {
                Some(Hit::Input(f)) => self.form_mut().pointer_down(&els, Some(f), x, shift, dpi, m),
                _ => self.form_mut().pointer_down(&els, None, x, shift, dpi, m),
            };
        }
        let (els, h) = self.build(panel, dpi, m);
        // A press outside an open menu closes it.
        if els.iter().any(|e| matches!(e, El::Menu(..))) && !matches!(hit, Some(Hit::Do(_))) {
            self.close_menus();
            return true;
        }
        match hit {
            Some(Hit::Scrollbar) => self.form_mut().scroll_press(y, panel, dpi, h),
            Some(Hit::Input(f)) => self.form_mut().pointer_down(&els, Some(f), x, shift, dpi, m),
            _ => self.form_mut().pointer_down(&els, None, x, shift, dpi, m),
        }
    }

    fn page_drag(
        &mut self,
        pressed: Hit<Self::H, Self::F>,
        x: i32,
        y: i32,
        panel: Rect,
        dpi: u32,
        m: &dyn Measure,
    ) -> bool {
        if let Some(els) = self.modal(panel, dpi, m) {
            return match pressed {
                Hit::Input(f) => self.form_mut().drag(&els, f, x, dpi, m),
                _ => false,
            };
        }
        let (els, h) = self.build(panel, dpi, m);
        match pressed {
            Hit::Scrollbar => self.form_mut().scroll_drag(y, panel, dpi, h),
            Hit::Input(f) => self.form_mut().drag(&els, f, x, dpi, m),
            _ => false,
        }
    }

    fn page_up(&mut self, hit: Hit<Self::H, Self::F>) {
        match hit {
            Hit::Do(h) => self.click(h),
            Hit::Reveal(f) => {
                if let Some(t) = self.form_mut().inputs.get_mut(&f) {
                    t.toggle_reveal();
                }
            }
            _ => {}
        }
    }

    fn page_key(&mut self, k: &Key) -> KeyReply {
        let order = self.order();
        self.form_mut().key(k, &order).0
    }

    /// Closes open menus (a press outside them).
    fn close_menus(&mut self) {}

    fn page_wheel(&mut self, delta: i32, panel: Rect, dpi: u32, m: &dyn Measure) -> bool {
        if self.modal(panel, dpi, m).is_some() {
            return false;
        }
        let (_, h) = self.build(panel, dpi, m);
        self.form_mut().wheel(delta, panel, dpi, h)
    }

    fn page_release(&mut self) {
        self.form_mut().grab = None;
    }

    /// The pointer was taken away during a drag (`ControlCenter::capture_lost`): lets go
    /// without completing anything. Not the same as [`FormPage::page_release`], where a page
    /// may act on the finished drag; a page with a drag of its own drops it here. Returns
    /// whether something was held.
    fn page_cancel(&mut self) -> bool {
        self.form_mut().grab.take().is_some()
    }

    fn page_blur(&mut self) -> bool {
        self.form_mut().blur().is_some()
    }

    #[allow(clippy::too_many_arguments)]
    fn page_paint(
        &mut self,
        out: &mut Frame,
        panel: Rect,
        dpi: u32,
        t: &Theme,
        m: &dyn Measure,
        hover: Option<Hit<Self::H, Self::F>>,
        pressed: Option<Hit<Self::H, Self::F>>,
    ) {
        let (els, h) = self.build(panel, dpi, m);
        self.form_mut().clamp_scroll(panel, dpi, h);
        let phs: Vec<(Self::F, &'static str)> = els
            .iter()
            .filter_map(|e| match e {
                El::Input(_, f, ph) => Some((*f, self.placeholder(*f, ph))),
                _ => None,
            })
            .collect();
        let modal = self.modal(panel, dpi, m);
        let mphs: Vec<(Self::F, &'static str)> = modal
            .iter()
            .flatten()
            .filter_map(|e| match e {
                El::Input(_, f, ph) => Some((*f, self.placeholder(*f, ph))),
                _ => None,
            })
            .collect();
        let lookup = move |f: Self::F, ph: &'static str| phs.iter().find(|x| x.0 == f).map(|x| x.1).unwrap_or(ph);
        // With a dialog open the page itself shows no hover.
        let (ph, pp) = if modal.is_some() {
            (None, None)
        } else {
            (hover, pressed)
        };
        self.form_mut().paint(els, out, panel, h, t, dpi, m, ph, pp, &lookup);
        if let Some(d) = modal {
            let mlookup = move |f: Self::F, ph: &'static str| mphs.iter().find(|x| x.0 == f).map(|x| x.1).unwrap_or(ph);
            self.form_mut()
                .paint_modal(d, out, panel, t, dpi, m, hover, pressed, &mlookup);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Find a setting" learns a page's labels from the helpers that draw them, only while
    /// recording (an ordinary build records nothing).
    #[test]
    fn labels_are_recorded_while_indexing() {
        let build = || {
            let mut v: Vec<El<u8, u8>> = Vec::new();
            let y = card_header(&mut v, 0, 0, 600, "時間服務（NTP）", None, 96);
            let rows = vec![("埠（UDP）".to_string(), "123".to_string(), Tone::Primary)];
            let m = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
            let y = value_rows(&mut v, 0, y, 600, &rows, 96, &m);
            field_row(&mut v, 0, y, 600, "帳號", 1u8, "", 200, 96);
            row_label(&mut v, 0, y + 40, 600, "間隔", 96);
            v.len()
        };
        let (n, labels) = record_labels(build);
        assert!(n > 0);
        let texts: Vec<&str> = labels.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(texts, vec!["時間服務（NTP）", "埠（UDP）", "帳號", "間隔"]);
        assert!(labels.iter().all(|(_, r)| r.w > 0 && r.h > 0));
        // Not recording: nothing kept (and nothing left over for the next recording).
        build();
        assert!(record_labels(|| ()).1.is_empty());
    }

    /// The jump highlight (Tor ui-design §5.2): accent at α 90 fading out with ease over 2 s,
    /// drawn around the target row (outset 10 × 2).
    #[test]
    fn jump_highlight_fades_over_two_seconds() {
        let t0 = std::time::Instant::now();
        let at = |ms: u64| highlight_alpha(t0, t0 + std::time::Duration::from_millis(ms));
        assert!((at(0) - 90.0 / 255.0).abs() < 1e-4);
        assert!((at(1000) - 45.0 / 255.0).abs() < 1e-3, "{}", at(1000));
        assert!(at(500) > at(1500));
        assert_eq!(at(2000), 0.0);
        let mut form: Form<u8> = Form {
            highlight: Some((Rect::new(20, 300, 200, 22), t0)),
            ..Form::default()
        };
        assert!(form.animating(t0 + std::time::Duration::from_millis(1999)));
        assert!(!form.animating(t0 + std::time::Duration::from_millis(2001)));
        let mut f = Frame::default();
        form.clock = Some(t0);
        form.paint::<u8>(
            Vec::new(),
            &mut f,
            Rect::new(0, 0, 800, 600),
            600,
            &Theme::new(true, nlm_fluent::theme::Accent::default()),
            96,
            &nlm_fluent::frame::ApproxMeasure { dpi: 96 },
            None,
            None,
            &|_, ph| ph,
        );
        let drawn = f.ops.iter().any(|o| {
            matches!(o, nlm_fluent::frame::Op::RoundRect { rect, .. }
                if *rect == Rect::new(10, 298, 220, 26))
        });
        assert!(drawn, "{:?}", f.ops);
    }
    use nlm_fluent::frame::ApproxMeasure;
    use nlm_fluent::theme::{Accent, Theme};

    /// An hour of history with a sample every 10 minutes is one line (it used to break at
    /// every sample: a tenth of an hour is shorter than the heartbeat); a 40-minute stop
    /// still breaks it.
    #[test]
    fn hour_chart_draws_lines() {
        let lines = |pts: Vec<(i64, f64)>| {
            let mut v: Vec<El<u8, u8>> = Vec::new();
            time_chart(
                &mut v,
                Rect::new(0, 0, 600, 100),
                96,
                40,
                0,
                3600,
                0.0,
                100.0,
                &[],
                &[],
                &[Series {
                    points: pts,
                    tone: Tone::Accent,
                    width: 2.0,
                    gap_zero: false,
                }],
            );
            v.iter().filter(|e| matches!(e, El::Line(..))).count()
        };
        assert_eq!(lines((0..7).map(|i| (i * 600, 50.0)).collect()), 1);
        assert_eq!(lines(vec![(0, 1.0), (600, 1.0), (3000, 1.0), (3600, 1.0)]), 2);
    }

    /// Events on a chart: a faint vertical line and an icon at the top at their time; close
    /// ones share one marker (the most severe icon); the read-out shows their text.
    #[test]
    fn event_markers_on_a_chart() {
        let area = Rect::new(0, 0, 640, 100);
        let ev = |ts, tone, text: &str| Marker {
            ts,
            tone,
            text: text.into(),
        };
        let marks = [
            ev(-50, Tone::Err, "before"),
            ev(1000, Tone::Secondary, "OL → OB CHRG"),
            ev(1005, Tone::Caution, "市電中斷"),
            ev(3000, Tone::Secondary, "市電恢復"),
            ev(4000, Tone::Err, "after"),
        ];
        let mut v: Vec<El<u8, u8>> = Vec::new();
        let pts = event_markers(&mut v, area, 96, 40, 0, 3600, &marks, &|t| t.to_string());
        assert!(!v.iter().any(|e| matches!(e, El::Glyph(..))), "icons come later");
        // The chart's lines, then the icons: no curve covers an icon.
        let series = [Series {
            points: (0..=3600).step_by(60).map(|t| (t, t as f64 / 36.0)).collect(),
            tone: Tone::Accent,
            width: 2.0,
            gap_zero: false,
        }];
        time_chart(&mut v, area, 96, 40, 0, 3600, 0.0, 100.0, &[], &[], &series);
        event_icons(&mut v, area, 96, 40, 0, 3600, &marks);
        let last_line = v.iter().rposition(|e| matches!(e, El::Line(..))).expect("a line");
        let first_fill = v.iter().position(|e| matches!(e, El::Fill(..))).unwrap();
        let first_glyph = v.iter().position(|e| matches!(e, El::Glyph(..))).unwrap();
        assert!(first_fill < last_line, "the marker lines stay behind the curves");
        assert!(first_glyph > last_line, "the icons are drawn over the curves");
        for (i, e) in v.iter().enumerate() {
            if matches!(e, El::Glyph(..)) {
                assert!(matches!(v[i - 1], El::Halo(..)), "each icon on a card-coloured disc");
            }
        }
        let probe = Probe {
            area: Rect::new(40, 0, 600, 100),
            ..Default::default()
        }
        .with_markers(pts);
        let glyphs: Vec<_> = v
            .iter()
            .filter_map(|e| match e {
                El::Glyph(r, c, _, tone) => Some((r.x, *c, *tone)),
                _ => None,
            })
            .collect();
        assert_eq!(glyphs.len(), 2, "{glyphs:?}");
        assert_eq!(glyphs[0].2, Tone::Caution, "the more severe of the two close ones");
        assert_eq!(v.iter().filter(|e| matches!(e, El::Fill(..))).count(), 2);
        let p = probe.nearest(glyphs[0].0 + 6, 50).unwrap();
        let text: Vec<_> = p.events.iter().map(|v| v.0.as_str()).collect();
        assert!(text.contains(&"OL → OB CHRG") && text.contains(&"市電中斷"), "{text:?}");
    }

    /// An event is easy to point at: within [`EVENT_SNAP`] px of its marker the read-out
    /// jumps to it, even with samples in every pixel column around it.
    #[test]
    fn pointer_snaps_to_nearby_events() {
        let area = Rect::new(40, 0, 600, 100);
        let samples: Vec<(i64, f64)> = (0..=3600).step_by(6).map(|t| (t, 50.0)).collect();
        let probe = chart_probe(
            Rect::new(0, 0, 640, 100),
            40,
            0,
            3600,
            0.0,
            100.0,
            &[("負載", "%", &samples, Tone::Accent)],
            &|t| t.to_string(),
        );
        let mut v: Vec<El<u8, u8>> = Vec::new();
        let marks = [Marker {
            ts: 1800,
            tone: Tone::Caution,
            text: "市電中斷".into(),
        }];
        let pts = event_markers(&mut v, Rect::new(0, 0, 640, 100), 96, 40, 0, 3600, &marks, &|t| {
            t.to_string()
        });
        let probe = probe.with_markers(pts);
        let ex = area.x + area.w / 2;
        for dx in [-8, -3, 0, 4, 8] {
            let p = probe.nearest(ex + dx, 50).unwrap();
            assert_eq!(p.events.len(), 1, "dx {dx}");
        }
        assert!(probe.nearest(ex + 20, 50).unwrap().events.is_empty());
        assert!(probe.nearest_x(ex + 6).unwrap().events.len() == 1);
    }

    /// Linked charts show the moment's values on each, but the events only on the chart
    /// under the pointer (not the same list twice).
    #[test]
    fn events_are_listed_once() {
        let pt = ProbePoint {
            x: 10.0,
            title: "t".into(),
            values: vec![(5.0, "負載：37.0%".into(), Tone::Accent)],
            events: vec![("市電中斷".into(), Tone::Caution)],
        };
        assert_eq!(readout_lines(&pt, true).len(), 2);
        assert_eq!(
            readout_lines(&pt, false),
            vec![("負載：37.0%".to_string(), Tone::Accent)]
        );
        // Many merged events (a long range): the first few, then how many more.
        let many = ProbePoint {
            events: (0..20).map(|i| (format!("e{i}"), Tone::Secondary)).collect(),
            ..pt
        };
        let lines = readout_lines(&many, true);
        assert_eq!(lines.len(), 1 + EVENTS_SHOWN + 1);
        assert_eq!(lines.last().unwrap().0, format!("… +{}", 20 - EVENTS_SHOWN));
    }

    /// Thirty days of samples on a 600 px chart: a few points per pixel column at most (the
    /// shape kept: minimum and maximum of each column), so long ranges stay fast.
    #[test]
    fn long_ranges_are_thinned_per_column() {
        let day = 86_400;
        let pts: Vec<(i64, f64)> = (0..30 * day)
            .step_by(30)
            .map(|t| (t, if t % 3600 == 0 { 90.0 } else { 20.0 + (t % 7) as f64 }))
            .collect();
        let mut v: Vec<El<u8, u8>> = Vec::new();
        time_chart(
            &mut v,
            Rect::new(0, 0, 640, 100),
            96,
            40,
            0,
            30 * day,
            0.0,
            100.0,
            &[],
            &[],
            &[Series {
                points: pts,
                tone: Tone::Accent,
                width: 2.0,
                gap_zero: true,
            }],
        );
        let lines: Vec<_> = v
            .iter()
            .filter_map(|e| match e {
                El::Line(p, ..) => Some(p),
                _ => None,
            })
            .collect();
        let n: usize = lines.iter().map(|l| l.len()).sum();
        assert!(n <= 4 * 600 + 8, "{n} points");
        // The hourly peaks (90 %) are still drawn.
        assert!(lines.iter().flat_map(|l| l.iter()).any(|p| p.1 < 12.0));
    }

    /// A long range comes thinned by the service (at most 600 samples: one every ~72 min
    /// over 30 days): that spacing is not "no data" either; a real stop (hours) still is.
    #[test]
    fn thinned_history_is_not_a_gap() {
        let day = 86_400;
        let t1 = 30 * day;
        let draw = |pts: Vec<(i64, f64)>| {
            let mut v: Vec<El<u8, u8>> = Vec::new();
            time_chart(
                &mut v,
                Rect::new(0, 0, 640, 100),
                96,
                40,
                0,
                t1,
                0.0,
                100.0,
                &[],
                &[],
                &[Series {
                    points: pts,
                    tone: Tone::Accent,
                    width: 2.0,
                    gap_zero: true,
                }],
            );
            v.iter()
                .filter_map(|e| match e {
                    El::Line(p, ..) => Some(p.iter().filter(|p| p.1 >= 99.0).count()),
                    _ => None,
                })
                .sum::<usize>()
        };
        let step = t1 / 600;
        let even: Vec<(i64, f64)> = (0..=600).map(|i| (i * step, 30.0)).collect();
        assert_eq!(draw(even.clone()), 0);
        // A 12-hour stop in the middle still drops to 0.
        let mut holed = even;
        holed.retain(|p| !(15 * day..15 * day + 12 * 3600).contains(&p.0));
        assert_eq!(draw(holed), 2);
    }

    /// Tor ui-design §5.5: when the range changes the drawn line rearranges, from its shape
    /// on screen to the new one, vertex by vertex at equal fractions of the length.
    #[test]
    fn lines_rearrange_between_ranges() {
        let day = 86_400;
        let pts: Vec<(i64, f64)> = (0..=7 * 24).map(|h| (h * 3600, (h % 24) as f64)).collect();
        // The last day of a week, as fractions of the chart: x from 0 to 1, values 0–23.
        let last_day = line_on_screen(&pts, 6 * day, 7 * day, 0.0, 23.0);
        assert_eq!(last_day.first().unwrap().0, 0.0);
        assert_eq!(last_day.last().unwrap().0, 1.0);
        assert_eq!(last_day.first().unwrap().1, 1.0);
        let week = line_on_screen(&pts, 0, 7 * day, 0.0, 23.0);
        // Start: the old shape; end: the new one; the vertex count is the larger.
        let start = morph_line(&last_day, &week, 0.0, 600.0, 120.0);
        assert_eq!(start.len(), week.len().max(last_day.len()));
        assert!((start[0].0 - last_day[0].0).abs() < 1e-4 && (start[0].1 - last_day[0].1).abs() < 1e-4);
        assert!((start.last().unwrap().0 - 1.0).abs() < 1e-4);
        assert_eq!(morph_line(&last_day, &week, 1.0, 600.0, 120.0), week);
        // Midway every vertex is halfway, and the line only stretches: x keeps its order.
        let mid = morph_line(&last_day, &week, 0.5, 600.0, 120.0);
        assert!(mid.windows(2).all(|w| w[1].0 >= w[0].0 - 1e-4));
        assert!((mid.last().unwrap().0 - 1.0).abs() < 1e-4);
        // Nothing drawn before: the new line at once.
        assert_eq!(morph_line(&[], &week, 0.2, 600.0, 120.0), week);
    }

    /// History older than a week is merged into 30-minute rows: their spacing is not
    /// "no data", so the load does not drop to 0 between them.
    #[test]
    fn compacted_history_is_not_a_gap() {
        let day = 86_400;
        let t1 = 30 * day;
        // 30-minute rows (with some jitter) until a week ago, then 10-minute samples.
        let mut pts: Vec<(i64, f64)> = (0..t1 - 7 * day)
            .step_by(1800)
            .map(|t| (t + (t / 1800 % 3) * 300, 30.0))
            .collect();
        pts.extend((t1 - 7 * day..=t1).step_by(600).map(|t| (t, 30.0)));
        let mut v: Vec<El<u8, u8>> = Vec::new();
        time_chart(
            &mut v,
            Rect::new(0, 0, 640, 100),
            96,
            40,
            0,
            t1,
            0.0,
            100.0,
            &[],
            &[],
            &[Series {
                points: pts,
                tone: Tone::Accent,
                width: 2.0,
                gap_zero: true,
            }],
        );
        let bottom = v
            .iter()
            .filter_map(|e| match e {
                El::Line(p, ..) => Some(p.iter().filter(|p| p.1 >= 99.0).count()),
                _ => None,
            })
            .sum::<usize>();
        assert_eq!(bottom, 0);
    }

    /// A load line over hours without data (the UPS was off) goes down to 0
    /// and back up instead of a straight line across, even where the chart would join it.
    #[test]
    fn no_data_drops_to_zero() {
        let draw = |gap_zero: bool| {
            let mut v: Vec<El<u8, u8>> = Vec::new();
            time_chart(
                &mut v,
                Rect::new(0, 0, 640, 100),
                96,
                40,
                0,
                24 * 3600,
                0.0,
                100.0,
                &[],
                &[],
                &[Series {
                    points: vec![(0, 15.0), (600, 16.0), (1200, 17.0), (9000, 28.0), (9600, 30.0)],
                    tone: Tone::Accent,
                    width: 2.0,
                    gap_zero,
                }],
            );
            v.into_iter()
                .filter_map(|e| match e {
                    El::Line(p, ..) => Some(p),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // Joined across 2 h 10 min on a 24 h chart without it.
        let plain = draw(false);
        assert_eq!(plain.len(), 1);
        assert!(plain[0].iter().all(|p| p.1 < 99.0));
        // With it: one line that touches the bottom (0) in the gap, then rises.
        let zero = draw(true);
        assert_eq!(zero.len(), 1);
        let bottom: Vec<_> = zero[0].iter().filter(|p| p.1 >= 99.0).collect();
        assert_eq!(bottom.len(), 2, "{:?}", zero[0]);
        assert!(bottom[0].0 > 40.0 && bottom[1].0 > bottom[0].0);
    }

    #[test]
    fn lines_reach_the_edges() {
        // A sample before the chart: the line starts at t0 with the value in between.
        assert_eq!(
            clip_points(&[(-100, 0.0), (100, 20.0), (200, 20.0)], 0, 1000, 600),
            vec![(0, 10.0), (100, 20.0), (200, 20.0)]
        );
        // Too old (a stop): not joined.
        assert_eq!(
            clip_points(&[(-1000, 0.0), (100, 20.0)], 0, 1000, 600),
            vec![(100, 20.0)]
        );
        // Past the end: cut at t1; one segment across the whole chart: both edges.
        assert_eq!(
            clip_points(&[(900, 0.0), (1100, 20.0)], 0, 1000, 600),
            vec![(900, 0.0), (1000, 10.0)]
        );
        assert_eq!(
            clip_points(&[(-100, 0.0), (1100, 120.0)], 0, 1000, 2000),
            vec![(0, 10.0), (1000, 110.0)]
        );
    }

    #[test]
    fn linked_read_outs_follow_the_pointer_and_glide() {
        let m = ApproxMeasure { dpi: 96 };
        let t = Theme::new(false, Accent::default());
        let panel = Rect::new(0, 0, 800, 600);
        let pts: Vec<(i64, f64)> = (0..=10).map(|i| (i * 10, i as f64)).collect();
        let probe = |y: i32| {
            let mut p = chart_probe(
                Rect::new(20, y, 500, 100),
                40,
                0,
                100,
                0.0,
                10.0,
                &[("a", "", &pts, Tone::Accent)],
                &|ts| ts.to_string(),
            );
            p.group = 1;
            El::<u8, u8>::Probe(Box::new(p))
        };
        let mut f = Form::<u8> {
            mouse: Some((300, 250)),
            ..Default::default()
        };
        let mut out = Frame::default();
        f.paint(
            vec![probe(100), probe(200)],
            &mut out,
            panel,
            600,
            &t,
            96,
            &m,
            None,
            None,
            &|_, p| p,
        );
        // The pointer is over the second chart; both show the same moment.
        assert_eq!(f.glides.len(), 2);
        let (a, b) = (f.glides[0].clone().unwrap(), f.glides[1].clone().unwrap());
        assert_eq!(a.x, b.x);
        // Moving the pointer starts a glide rather than a jump.
        f.mouse = Some((500, 250));
        let mut out = Frame::default();
        f.paint(
            vec![probe(100), probe(200)],
            &mut out,
            panel,
            600,
            &t,
            96,
            &m,
            None,
            None,
            &|_, p| p,
        );
        let c = f.glides[1].clone().unwrap();
        assert!(c.x > b.x && f.gliding);
        // Away from the charts the read-outs go.
        f.mouse = Some((700, 50));
        let mut out = Frame::default();
        f.paint(
            vec![probe(100), probe(200)],
            &mut out,
            panel,
            600,
            &t,
            96,
            &m,
            None,
            None,
            &|_, p| p,
        );
        assert!(f.glides.iter().all(|g| g.is_none()));
    }

    fn knob_x(out: &Frame) -> f32 {
        out.ops
            .iter()
            .rev()
            .find_map(|o| match o {
                nlm_fluent::frame::Op::Circle { cx, .. } => Some(*cx),
                _ => None,
            })
            .expect("a knob")
    }

    /// Tor ui-design §5.4: a card's chevron morphs v ↔ ^ on a standard spring (no glyph
    /// swap); one seen for the first time is settled.
    #[test]
    fn card_chevron_morphs_on_a_spring() {
        let t = Theme::new(true, Accent::default());
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 800, 600);
        let t0 = std::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut f = Form::<u8>::default();
        // The chevron's tip y: below the centre for v, above it for ^.
        let tip = |f: &mut Form<u8>, open: bool, at| {
            f.clock = Some(at);
            let mut out = Frame::default();
            f.paint(
                vec![El::<u8, u8>::Chevron(Rect::new(100, 100, 22, 22), "sbom".into(), open)],
                &mut out,
                panel,
                600,
                &t,
                96,
                &m,
                None,
                None,
                &|_, p| p,
            );
            out.ops
                .iter()
                .find_map(|o| match o {
                    nlm_fluent::frame::Op::Stroke { points, .. } => Some(points[1].1),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(tip(&mut f, false, t0), 113.0, "v, settled at first sight");
        assert_eq!(tip(&mut f, true, ms(10)), 113.0);
        assert!(f.animating(ms(40)));
        let mid = tip(&mut f, true, ms(90));
        assert!(mid < 113.0 && mid > 109.0, "{mid}");
        assert!((tip(&mut f, true, ms(1500)) - 109.0).abs() < 0.01, "^");
    }

    /// Folding content (Tor ui-design §5.4): the placeholder is the content's height × t,
    /// what follows moves up by the rest, the card holding it shrinks the same, the content
    /// is clipped to the placeholder (14 px wider each side), slides from 20 px above and
    /// fades in at 1.35 × t.
    #[test]
    fn folds_animate_their_height() {
        let els = || {
            vec![
                El::<u8, u8>::Card(Rect::new(10, 50, 300, 170)),
                El::Text(Rect::new(20, 60, 100, 20), "header".into(), Font::Body, Tone::Primary),
                El::Fold(Rect::new(10, 100, 300, 0), "f".into(), true, 0.0),
                El::Text(Rect::new(20, 110, 100, 20), "inside".into(), Font::Body, Tone::Primary),
                El::FoldEnd(200),
                El::Card(Rect::new(10, 230, 300, 40)),
            ]
        };
        let mut v = els();
        apply_folds(&mut v, &|_, _| 0.5);
        let rect = |e: &El<u8, u8>| match e {
            El::Card(r) | El::Text(r, ..) | El::Fold(r, ..) => *r,
            _ => panic!(),
        };
        assert_eq!(rect(&v[0]).h, 170 - 50, "the card holding it shrinks");
        assert_eq!(rect(&v[1]).y, 60, "the header stays");
        assert_eq!(rect(&v[2]), Rect::new(10 - 14, 100, 300 + 28, 50), "clip: h × t");
        assert!(matches!(v[2], El::Fold(_, _, _, k) if (k - 0.5).abs() < 1e-6));
        assert_eq!(rect(&v[3]).y, 110 - 10, "slides from 20 px above");
        assert_eq!(rect(&v[5]).y, 230 - 50, "what follows moves up");
        // Open: nothing moves.
        let mut v = els();
        apply_folds(&mut v, &|_, _| 1.0);
        assert_eq!(rect(&v[5]).y, 230);
        assert_eq!(rect(&v[3]).y, 110);
        // Painting: the content is drawn faded, inside the clip; closed: not drawn at all.
        let t = Theme::new(true, Accent::default());
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 800, 600);
        let t0 = std::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut f = Form::<u8>::default();
        let paint = |f: &mut Form<u8>, open: bool, at| {
            f.clock = Some(at);
            let mut v = els();
            if let El::Fold(_, _, o, _) = &mut v[2] {
                *o = open;
            }
            let mut out = Frame::default();
            f.paint(v, &mut out, panel, 600, &t, 96, &m, None, None, &|_, p| p);
            out.ops.iter().find_map(|o| match o {
                nlm_fluent::frame::Op::Text(x) if x.text == "inside" => Some(x.alpha),
                _ => None,
            })
        };
        assert_eq!(paint(&mut f, true, t0), Some(1.0), "open at first sight");
        assert!(f.fold_shown("f", true));
        // Closing: still drawn (fading) for 220 ms, then gone.
        assert_eq!(paint(&mut f, false, ms(10)), Some(1.0));
        assert!(f.fold_shown("f", false), "the page keeps building it while it closes");
        assert!(f.animating(ms(100)));
        let a = paint(&mut f, false, ms(170)).unwrap();
        assert!(a < 1.0 && a > 0.0, "{a}");
        assert_eq!(paint(&mut f, false, ms(240)), None);
        f.clock = Some(ms(240));
        assert!(!f.fold_shown("f", false));
        assert!(!f.animating(ms(240)));
    }

    /// Tor ui-design §5.2 / §6.1: a toggle's knob moves on a spring after its value changes,
    /// and one seen for the first time is already in place.
    #[test]
    fn toggle_knob_springs_and_first_sight_is_settled() {
        let t = Theme::new(false, Accent::default());
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 800, 600);
        let rect = Rect::new(100, 200, 40, 20);
        let t0 = std::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut f = Form::<u8>::default();
        let paint = |f: &mut Form<u8>, on: bool, at| {
            f.clock = Some(at);
            let mut out = Frame::default();
            f.paint(
                vec![El::Toggle(rect, 7u8, on, true)],
                &mut out,
                panel,
                600,
                &t,
                96,
                &m,
                None,
                None,
                &|_, p| p,
            );
            knob_x(&out)
        };
        assert_eq!(paint(&mut f, true, t0), 130.0, "first sight: in place");
        assert!(!f.animating(t0));
        // Turn it off: it starts where it was and travels left on a spring.
        assert_eq!(paint(&mut f, false, ms(10)), 130.0);
        assert!(f.animating(ms(60)));
        let mid = paint(&mut f, false, ms(90));
        assert!(mid < 130.0 && mid > 108.0, "{mid}");
        let mut low = f32::MAX;
        for n in (100..900).step_by(8) {
            low = low.min(paint(&mut f, false, ms(n)));
        }
        assert!(
            (108.5..110.0).contains(&low),
            "slight overshoot, held within 8.5 px: {low}"
        );
        assert_eq!(paint(&mut f, false, ms(1500)), 110.0);
        assert!(!f.animating(ms(1500)));
    }

    /// Tor ui-design §5.3: a pressed control in a form gets the press mask, a released one
    /// does not; pressing a big card header (taller than 120, wider than 240) shows none.
    #[test]
    fn pressed_form_controls_get_the_press_mask() {
        let t = Theme::new(true, Accent::default());
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 800, 600);
        let (color, alpha) = t.pressed_overlay();
        let masks = |els: Vec<El<u8, u8>>, pressed: Option<Hit<u8, u8>>| {
            let mut f = Form::<u8>::default();
            let mut out = Frame::default();
            f.paint(els, &mut out, panel, 600, &t, 96, &m, None, pressed, &|_, p| p);
            out.ops
                .iter()
                .filter(|o| {
                    matches!(o, nlm_fluent::frame::Op::RoundRect { fill, alpha: a, border: None, .. }
                        if *fill == color && (*a - alpha).abs() < 1e-6)
                })
                .count()
        };
        let r = Rect::new(100, 100, 120, 30);
        let all = |r: Rect| {
            vec![
                vec![El::Button(r, 1u8, "a".into(), false, true)],
                vec![El::Subtle(r, 1u8, "a".into(), true)],
                vec![El::Danger(r, 1u8, "a".into(), true, false)],
                vec![El::Row(r, 1u8, true)],
                vec![El::Toggle(Rect::new(100, 100, 40, 20), 1u8, true, true)],
            ]
        };
        for els in all(r) {
            assert_eq!(masks(els, Some(Hit::Do(1))), 1);
        }
        for els in all(r) {
            assert_eq!(masks(els, None), 0);
        }
        assert_eq!(
            masks(vec![El::Row(Rect::new(20, 100, 700, 140), 1u8, true)], Some(Hit::Do(1))),
            0
        );
    }

    /// Tor ui-design §6.1 / §6.5: a switch's right end 30 px from the row's right; a row-end
    /// flat button 28 high centred on the switch axis 50 px in (moved left when wider than
    /// 100); a dialog's confirm is primary on the left, Cancel standard on the right, the same
    /// width (at least 120) and 30 high.
    #[test]
    fn row_end_switch_and_dialog_buttons() {
        let m = ApproxMeasure { dpi: 96 };
        let t = toggle_rect(500, 100, 96);
        assert_eq!(t, Rect::new(430, 90, 40, 20));
        let r = row_end_rect(500, 100, "Edit", 96, &m);
        assert_eq!((r.x + r.w / 2, r.y, r.h), (450, 86, 28));
        assert_eq!(r.w, 54, "max(54, text + 20)");
        let wide = "a much longer row-end label";
        let r = row_end_rect(500, 100, wide, 96, &m);
        assert_eq!(r.right(), 500, "too wide to centre: it ends at the row's right");
        let mut v: Vec<El<u8, u8>> = Vec::new();
        let (a, b) = dialog_buttons(&mut v, 0, 10, 600, (1, "Save", true, true), (2, "Cancel", true), 96, &m);
        assert!(a.x < b.x && a.w == b.w && a.w >= 120 && a.h == 30);
        assert_eq!(b.x - a.right(), 8);
        assert_eq!(a.x + (b.right() - a.x) / 2, 300, "centred");
        assert!(matches!(v[0], El::Confirm(_, 1, _, true, true)));
        assert!(matches!(v[1], El::Button(_, 2, _, false, true)));
    }

    /// Tor ui-design §6.2: 28 high, segments text + 28 wide inset 2 px and 24 high, outer
    /// radius 7, pill radius 5 in the accent with white text, the pill's edges on springs.
    #[test]
    fn segmented_control_follows_the_spec() {
        use nlm_fluent::frame::Op;
        let t = Theme::new(false, Accent::default());
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 800, 600);
        let build = |sel: u8| {
            let mut v: Vec<El<u8, u8>> = Vec::new();
            let outer = segments(
                &mut v,
                100,
                50,
                &[(1, "AA", sel == 1), (2, "BBBBBBBB", sel == 2)],
                true,
                96,
                &m,
            );
            (v, outer)
        };
        let (v, outer) = build(1);
        let El::Segments(r, segs, true) = &v[0] else {
            panic!("one element")
        };
        assert_eq!(*r, outer);
        let w = |text: &str| m.text_width(text, Font::Body) + 28;
        assert_eq!((outer.x, outer.y, outer.h), (100, 50, 28));
        assert_eq!(outer.w, w("AA") + w("BBBBBBBB") + 4);
        assert_eq!(segs[0].rect, Rect::new(102, 52, w("AA"), 24));
        assert_eq!(segs[1].rect, Rect::new(102 + w("AA"), 52, w("BBBBBBBB"), 24));
        let form = Form::<u8>::default();
        assert_eq!(form.hit_fixed(&v, segs[1].rect.x + 3, 60, 96), Hit::Do(2));
        assert_eq!(form.hit_fixed(&v, 99, 60, 96), Hit::Area);

        let t0 = std::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut f = Form::<u8>::default();
        let paint = |f: &mut Form<u8>, sel: u8, at, hover: Option<Hit<u8, u8>>, pressed: Option<Hit<u8, u8>>| {
            f.clock = Some(at);
            let mut out = Frame::default();
            f.paint(
                build(sel).0,
                &mut out,
                panel,
                600,
                &t,
                96,
                &m,
                hover,
                pressed,
                &|_, p| p,
            );
            out.ops
        };
        let rounds = |ops: &[Op]| -> Vec<(Rect, f32, u32)> {
            ops.iter()
                .filter_map(|o| match o {
                    Op::RoundRect { rect, radii, fill, .. } => Some((*rect, radii[0], *fill)),
                    _ => None,
                })
                .collect()
        };
        let ops = paint(&mut f, 1, t0, None, None);
        let r = rounds(&ops);
        assert_eq!((r[0].0, r[0].1, r[0].2), (outer, 7.0, t.btn_bg));
        assert_eq!(
            (r[1].0, r[1].1, r[1].2),
            (segs[0].rect, 5.0, t.accent.base),
            "pill on first sight"
        );
        let colors: Vec<_> = ops
            .iter()
            .filter_map(|o| match o {
                Op::Text(x) => Some(x.color),
                _ => None,
            })
            .collect();
        assert_eq!(colors, vec![t.accent.on_accent(), t.text_primary]);
        // Hovering the other segment fills it; pressing adds the press mask.
        paint(&mut f, 1, ms(5), Some(Hit::Do(2)), None);
        let ops = paint(&mut f, 1, ms(300), Some(Hit::Do(2)), None);
        assert!(rounds(&ops)
            .iter()
            .any(|x| x.0 == segs[1].rect && x.2 == t.btn_hover_bg));
        let n = paint(&mut f, 1, ms(301), Some(Hit::Do(2)), Some(Hit::Do(2))).len();
        assert_eq!(n, ops.len() + 1);
        // Select the other segment: the pill's edges each travel on a spring, so it stretches.
        paint(&mut f, 2, ms(10), None, None);
        assert!(f.animating(ms(60)));
        let mid = rounds(&paint(&mut f, 2, ms(80), None, None))[1].0;
        let (a, b) = (segs[0].rect, segs[1].rect);
        assert!(mid.x > a.x && mid.x < b.x, "left edge on its way: {mid:?}");
        assert!(
            mid.right() > a.right() && mid.right() < b.right() + 4,
            "right edge too: {mid:?}"
        );
        assert!(mid.w > a.w, "stretched towards the wider segment: {}", mid.w);
        let done = paint(&mut f, 2, ms(2000), None, None);
        assert_eq!(rounds(&done)[1].0, b);
        assert!(!f.animating(ms(2000)));
        let colors: Vec<_> = done
            .iter()
            .filter_map(|o| match o {
                Op::Text(x) => Some(x.color),
                _ => None,
            })
            .collect();
        assert_eq!(colors, vec![t.text_primary, t.accent.on_accent()]);
    }

    /// Tor ui-design §5.2: a control's hover fades in over 120 ms, and out while the next one
    /// fades in; a control first seen under the pointer is already hovered.
    #[test]
    fn form_hover_fades_between_controls() {
        use nlm_fluent::frame::Op;
        let t = Theme::new(false, Accent::default());
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(0, 0, 800, 600);
        let (a, b) = (Rect::new(100, 100, 100, 30), Rect::new(300, 100, 100, 30));
        let t0 = std::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut f = Form::<u8>::default();
        let fills = |f: &mut Form<u8>, at, hover: Option<u8>| -> (u32, u32) {
            f.clock = Some(at);
            let mut out = Frame::default();
            f.paint(
                vec![
                    El::Button(a, 1u8, "a".into(), false, true),
                    El::Button(b, 2u8, "b".into(), false, true),
                ],
                &mut out,
                panel,
                600,
                &t,
                96,
                &m,
                hover.map(Hit::Do),
                None,
                &|_, p| p,
            );
            let of = |r: Rect| {
                out.ops
                    .iter()
                    .find_map(|o| match o {
                        Op::RoundRect { rect, fill, .. } if *rect == r => Some(*fill),
                        _ => None,
                    })
                    .unwrap()
            };
            (of(a), of(b))
        };
        let (rest, hov) = (t.btn_bg, t.btn_hover_bg);
        assert_eq!(fills(&mut f, t0, None), (rest, rest));
        assert!(!f.animating(t0));
        fills(&mut f, ms(10), Some(1));
        assert!(f.animating(ms(40)), "repaints while it fades");
        let mid = fills(&mut f, ms(70), Some(1)).0;
        assert_eq!(mid, nlm_fluent::color::lerp(rest, hov, 0.5));
        assert_eq!(fills(&mut f, ms(300), Some(1)), (hov, rest));
        assert!(!f.animating(ms(300)));
        // Move to the second: the first fades out while the second fades in.
        fills(&mut f, ms(400), Some(2));
        let (x, y) = fills(&mut f, ms(460), Some(2));
        let half = nlm_fluent::color::lerp(rest, hov, 0.5);
        assert_eq!((x, y), (half, half));
        assert_eq!(fills(&mut f, ms(700), Some(2)), (rest, hov));
    }

    /// The reason of a failure comes from another program: control and invisible characters
    /// are dropped, line breaks become spaces, and the length is bounded.
    #[test]
    fn a_reason_is_plain_and_bounded() {
        assert_eq!(reason(" pipe\r\nbroken\u{202E}\u{1b}[31m\0 "), "pipe  broken[31m");
        assert_eq!(reason(&"長".repeat(100_000)).chars().count(), 300);
        assert_eq!(reason(""), "");
    }

    /// The reason stays until a read succeeds; an error not waited for is not noted.
    #[test]
    fn a_failed_read_stays_until_one_succeeds() {
        let now = std::time::Instant::now();
        let mut r = Reading::default();
        r.fail("not asked", now);
        assert!(r.error().is_none() && r.settled());
        r.ask();
        assert!(!r.settled() && !r.can_retry());
        r.fail("pipe", now);
        assert!(r.error() == Some("pipe") && r.can_retry() && !r.settled());
        r.ask();
        assert!(r.error() == Some("pipe") && !r.can_retry());
        r.done(now);
        assert!(r.error().is_none() && r.settled());
    }

    /// Any reason stays inside the page: it wraps, and the text ends left of the button.
    #[test]
    fn a_message_row_stays_inside_its_width() {
        for dpi in [96, 144, 192] {
            let m = ApproxMeasure { dpi };
            for text in ["x".to_string(), "w".repeat(300), "長".repeat(300)] {
                for label in [None, Some("重新讀取"), Some("Read again")] {
                    let r = message_row(20, 40, scale(700, dpi), &text, label, dpi, &m);
                    assert!(r.text.x == 20 && r.text.y > 40 && r.bottom >= r.text.bottom());
                    assert!(r.text.right() <= 20 + scale(700, dpi));
                    assert_eq!(r.lines > 1, m.text_width(&text, Font::Caption) > r.text.w);
                    if label.is_some() {
                        assert!(r.text.right() < r.button.x && r.button.right() <= 20 + scale(700, dpi));
                        assert!(r.bottom >= r.button.bottom());
                    }
                }
            }
        }
    }

    /// The failure of an operation goes with the next success the page asked for afterwards.
    #[test]
    fn a_failed_operation_stays_until_a_later_success() {
        let now = std::time::Instant::now();
        let mut f = Failure::default();
        assert_eq!(f.text(Lang::Zh), None);
        // A read already under way says nothing about an operation that failed since.
        f.ask();
        f.answered(Err("pi\u{202E}pe\r\nx".into()), now);
        f.read(now);
        assert_eq!(f.text(Lang::Zh).as_deref(), Some("操作失敗：pipe  x"));
        assert_eq!(f.text(Lang::En).as_deref(), Some("The operation failed: pipe  x"));
        assert_eq!(f.text(Lang::Ja).as_deref(), Some("操作に失敗しました：pipe  x"));
        f.ask();
        assert!(f.text(Lang::Zh).is_some(), "asked is not answered");
        f.read(now);
        assert_eq!(f.text(Lang::Zh), None);
        // Another failure replaces it; a success or "refresh" clears it.
        f.answered(Err("a".into()), now);
        f.answered(Err("b".into()), now);
        assert_eq!(f.text(Lang::Zh).as_deref(), Some("操作失敗：b"));
        f.answered(Ok(()), now);
        assert_eq!(f.text(Lang::Zh), None);
        f.answered(Err("a".into()), now);
        f.clear(now);
        assert_eq!(f.text(Lang::Zh), None);
    }

    /// The line comes in over 0.22 s and goes the same way, from the moment the reason
    /// changes; turned around half way it goes on from where it is; another reason takes the
    /// place of the one shown at once.
    #[test]
    fn a_notice_comes_and_goes() {
        ANIMATIONS.with(|a| a.set(true));
        let t0 = std::time::Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let mut n = Notice::default();
        assert_eq!((n.shown(t0), n.animating(t0)), (None, false));
        n.set(None, t0);
        assert!(n.shown(t0).is_none() && !n.animating(t0), "nothing to take away");
        n.set(Some("a".into()), t0);
        assert_eq!(
            (n.shown(t0), n.shown(at(110)), n.shown(at(220))),
            (Some(0.0), Some(0.5), Some(1.0))
        );
        assert!(n.animating(at(219)) && !n.animating(at(220)));
        // Said again, or something else: no replay.
        n.set(Some("a".into()), at(300));
        n.set(Some("b".into()), at(300));
        assert_eq!(
            (n.shown(at(300)), n.last(), n.animating(at(300))),
            (Some(1.0), "b", false)
        );
        // Away: the text stays until it is gone.
        n.set(None, at(1000));
        assert_eq!((n.shown(at(1000)), n.shown(at(1110))), (Some(1.0), Some(0.5)));
        assert_eq!((n.why(), n.last()), (None, "b"));
        // Back half way, and away again.
        n.set(Some("b".into()), at(1110));
        assert_eq!(n.shown(at(1110)), Some(0.5));
        assert!(n.shown(at(1200)) > Some(0.5));
        let k = n.shown(at(1200));
        n.set(None, at(1200));
        assert_eq!(n.shown(at(1200)), k);
        assert_eq!((n.shown(at(1420)), n.animating(at(1420))), (None, false));
        // Without the system's animations it is there, and gone, at once.
        ANIMATIONS.with(|a| a.set(false));
        n.set(Some("c".into()), at(2000));
        assert_eq!((n.shown(at(2000)), n.animating(at(2000))), (Some(1.0), false));
        n.set(None, at(2001));
        assert_eq!((n.shown(at(2001)), n.animating(at(2001))), (None, false));
    }

    /// Of a line on its way, what is not seen cannot be clicked, and what it covers can.
    #[test]
    fn only_the_seen_part_of_a_notice_is_clicked() {
        let els = |k: f32| {
            vec![
                El::<u8, u8>::Button(Rect::new(0, 200, 100, 30), 1, "below".into(), false, true),
                El::Reveal(Rect::new(0, 200, 100, 10), k, true),
                El::Subtle(Rect::new(0, 195, 100, 28), 2, "again".into(), true),
                El::FoldEnd(210),
                El::Button(Rect::new(0, 240, 100, 30), 3, "after".into(), false, true),
            ]
        };
        let (f, panel) = (Form::<u8>::default(), Rect::new(0, 0, 800, 600));
        for (y, want) in [
            (196, Hit::Area),
            (205, Hit::Do(2)),
            (215, Hit::Do(1)),
            (245, Hit::Do(3)),
        ] {
            assert_eq!(f.hit(&els(0.5), 50, y, panel, 96, 600), want, "{y}");
            assert_eq!(f.hit_fixed(&els(0.5), 50, y, 96), want, "{y}");
        }
    }
}

/// What a page with message lines ([`Notice`]) keeps to, checked on the real pages.
#[cfg(test)]
pub(crate) mod notice_checks {
    use super::*;
    use nlm_fluent::frame::{ApproxMeasure, Op};
    use nlm_fluent::theme::{Accent, Theme};
    use std::time::{Duration, Instant};

    type Els<P> = Vec<El<<P as FormPage>::H, <P as FormPage>::F>>;

    /// The dialog when one is open, else the page.
    fn els<P: FormPage>(p: &P, panel: Rect, dpi: u32) -> Els<P> {
        let m = ApproxMeasure { dpi };
        p.modal(panel, dpi, &m).unwrap_or_else(|| p.build(panel, dpi, &m).0)
    }

    fn top<H, F>(e: &El<H, F>) -> Option<i32> {
        match e {
            El::Card(r)
            | El::Text(r, ..)
            | El::Para(r, ..)
            | El::Button(r, ..)
            | El::Subtle(r, ..)
            | El::Icon(r, ..)
            | El::Admin(r, ..)
            | El::Confirm(r, ..)
            | El::Toggle(r, ..)
            | El::Input(r, ..)
            | El::Dialog(r)
            | El::Seam(r)
            | El::Row(r, ..)
            | El::Glyph(r, ..) => Some(r.y),
            _ => None,
        }
    }

    /// Where everything but the lines is, and the page's (or dialog's) height; what follows a
    /// line must begin below what is seen of it.
    fn rest<P: FormPage>(p: &P, panel: Rect, dpi: u32) -> Vec<i32> {
        let (mut out, mut line, mut floor) = (Vec::new(), None, i32::MIN);
        for e in &els(p, panel, dpi) {
            match e {
                El::Reveal(clip, ..) => {
                    assert!(clip.y >= floor, "one line over another");
                    assert!(clip.x >= panel.x && clip.right() <= panel.right());
                    line = Some(*clip);
                }
                El::FoldEnd(_) if line.is_some() => floor = line.take().unwrap().bottom(),
                _ if line.is_some() => {}
                e => {
                    let Some(y) = top(e) else { continue };
                    assert!(y >= floor, "content at {y} over a line down to {floor}");
                    out.push(y);
                    if let El::Dialog(r) = e {
                        out.push(r.h);
                    }
                }
            }
        }
        if p.modal(panel, dpi, &ApproxMeasure { dpi }).is_none() {
            out.push(p.build(panel, dpi, &ApproxMeasure { dpi }).1);
        }
        out
    }

    /// Every control that is drawn as usable is hit where it is laid out.
    fn controls_answer<P: FormPage>(p: &P, panel: Rect, dpi: u32) {
        let m = ApproxMeasure { dpi };
        let (mut line, mut tries) = (false, 0);
        let all = els(p, panel, dpi);
        for e in &all {
            match e {
                El::Reveal(..) => line = true,
                El::FoldEnd(_) => line = false,
                El::Button(r, h, _, _, true)
                | El::Subtle(r, h, _, true)
                | El::Icon(r, h, _, _, true)
                | El::Confirm(r, h, _, _, true)
                | El::Toggle(r, h, _, true)
                    if !line =>
                {
                    let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
                    // Building a page for each is slow: only some go the whole way.
                    if tries < 3 {
                        assert_eq!(p.page_hit(x, y, panel, dpi, &m), Some(Hit::Do(*h)));
                    }
                    tries += 1;
                    assert_eq!(p.form().hit_fixed(&all, x, y, dpi), Hit::Do(*h));
                }
                _ => {}
            }
        }
    }

    /// Paints the page; the opacity of the text that contains `what`, if drawn.
    fn painted<P: FormPage>(p: &mut P, panel: Rect, dpi: u32, what: &str) -> Option<f32> {
        let t = Theme::new(true, Accent::default());
        let mut f = Frame::default();
        p.page_paint(&mut f, panel, dpi, &t, &ApproxMeasure { dpi }, None, None);
        let mut found = f.ops.iter().filter_map(|o| match o {
            Op::Text(x) if x.text.contains(what) => Some(x.alpha),
            _ => None,
        });
        found.next_back()
    }

    /// `make`: a page (or its open dialog) without the line; `fail` and `over` make it come
    /// and go, `fail` with the reason given; `reload`: the button in it, if any.
    pub(crate) fn check<P: FormPage>(
        make: impl Fn() -> P,
        fail: impl Fn(&mut P, &str),
        over: impl Fn(&mut P),
        reload: Option<P::H>,
    ) {
        ANIMATIONS.with(|a| a.set(true));
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        for (dpi, words) in [(96, 1), (96, 75), (144, 75), (192, 75)] {
            let m = ApproxMeasure { dpi };
            let panel = Rect::new(scale(195, dpi), 0, scale(945, dpi), scale(4000, dpi));
            let why = "zzz ".repeat(words);
            ANIMATIONS.with(|a| a.set(false)); // Lines there from the start do not move.
            let mut p = make();
            ANIMATIONS.with(|a| a.set(true));
            let set = |p: &mut P, ms: u64| p.form_mut().clock = Some(at(ms));
            // Where the button is hit, over the whole width of the page's right part.
            let clicks = |p: &P| -> usize {
                let all = els(p, panel, dpi);
                let button = all.iter().find_map(|e| match e {
                    El::Subtle(r, h, ..) if Some(*h) == reload => Some(*r),
                    _ => None,
                });
                let Some(b) = button else { return 0 };
                let x = b.x + b.w / 2;
                let hit = |y: &i32| Some(p.form().hit_fixed(&all, x, *y, dpi)) == reload.map(Hit::Do);
                let rows: Vec<i32> = (b.y - b.h..b.bottom() + b.h).filter(hit).collect();
                // The page's own hit test says the same at both ends.
                let whole = |y: i32| p.page_hit(x, y, panel, dpi, &m) == reload.map(Hit::Do);
                if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
                    assert!(whole(*first) && whole(*last) && !whole(first - 1) && !whole(last + 1));
                } else {
                    assert!(!whole(b.y + b.h / 2));
                }
                rows.len()
            };
            set(&mut p, 0);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), None);
            let before = rest(&p, panel, dpi);

            // In: from where everything was, all the way without a step back.
            fail(&mut p, &why);
            let alike = rest(&p, panel, dpi).len() == before.len();
            if alike {
                assert_eq!(rest(&p, panel, dpi), before, "no jump at the start");
            }
            assert_eq!(clicks(&p), 0, "nothing of it is seen yet");
            let run = |p: &mut P, from: u64| -> Vec<Vec<i32>> {
                (0..=11)
                    .map(|i| {
                        set(p, from + i * 20);
                        controls_answer(p, panel, dpi);
                        rest(p, panel, dpi)
                    })
                    .collect()
            };
            let one_way = |steps: &[Vec<i32>]| {
                let (a, b) = (&steps[0], &steps[steps.len() - 1]);
                assert_ne!(a, b, "it moves");
                for w in steps.windows(2) {
                    assert_eq!(w[0].len(), a.len());
                    for i in 0..a.len() {
                        let step = (w[1][i] - w[0][i]) * (b[i] - a[i]).signum();
                        assert!(step >= 0, "a step back: {} → {}", w[0][i], w[1][i]);
                        // The curve is at most 28 % of the way in 20 ms.
                        let most = (b[i] - a[i]).abs() * 28 / 100 + 3;
                        assert!(step <= most, "a jump: {} → {}", w[0][i], w[1][i]);
                    }
                }
            };
            set(&mut p, 0);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), None, "not drawn at 0");
            assert!(p.form().animating(at(0)), "the window goes on painting");
            one_way(&run(&mut p, 0));
            set(&mut p, 80);
            let a = painted(&mut p, panel, dpi, "zzz").unwrap();
            assert!(a > 0.0 && a < 1.0, "{a}");
            assert!(p.form().animating(at(80)));
            if reload.is_some() {
                set(&mut p, 80);
                let part = clicks(&p);
                set(&mut p, 220);
                let whole = clicks(&p);
                assert_eq!((part < whole, whole as i32), (true, scale(m::FLAT_BUTTON_H, dpi)));
            }
            set(&mut p, 220);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), Some(1.0));
            assert!(!p.form().animating(at(1000)), "still once it is there");
            let there = rest(&p, panel, dpi);

            // Failed again, for the same and for another reason: no replay.
            set(&mut p, 1000);
            fail(&mut p, &why);
            assert_eq!(rest(&p, panel, dpi), there);
            painted(&mut p, panel, dpi, "zzz");
            assert!(!p.form().animating(at(1000)));
            fail(&mut p, "yyy");
            assert_eq!(painted(&mut p, panel, dpi, "yyy"), Some(1.0));
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), None);
            assert!(!p.form().animating(at(1000)));
            fail(&mut p, &why);

            // Out: from where it is, the button dead, down to nothing.
            set(&mut p, 2000);
            over(&mut p);
            painted(&mut p, panel, dpi, "zzz");
            assert!(p.form().animating(at(2000)));
            let steps = run(&mut p, 2000);
            one_way(&steps);
            if alike {
                assert_eq!((&steps[0], &steps[11]), (&there, &before));
            }
            for ms in [2000, 2010, 2060, 2110, 2160, 2210, 2220] {
                set(&mut p, ms);
                assert_eq!(clicks(&p), 0, "at {ms}");
            }
            set(&mut p, 2110);
            let a = painted(&mut p, panel, dpi, "zzz").unwrap();
            assert!(a > 0.0 && a < 1.0, "{a}");

            // Turned around half way: on from there, both ways.
            let half = rest(&p, panel, dpi);
            fail(&mut p, &why);
            assert_eq!(rest(&p, panel, dpi).last(), half.last());
            if alike {
                assert_eq!(rest(&p, panel, dpi), half);
            }
            set(&mut p, 2200);
            let most = rest(&p, panel, dpi);
            assert_ne!(most.last(), half.last());
            over(&mut p);
            assert_eq!(rest(&p, panel, dpi).last(), most.last());
            set(&mut p, 2420);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), None);
            // A switch of the page first shown meanwhile may take a little longer.
            assert!(!p.form().revealing, "nothing left to paint");
            assert!(!p.form().animating(at(2990)), "nothing left to paint");

            // It failed while the page was not shown: there when the page opens.
            set(&mut p, 3000);
            fail(&mut p, &why);
            set(&mut p, 9000);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), Some(1.0));
            assert!(!p.form().animating(at(9000)));
            set(&mut p, 9500);
            over(&mut p);
            set(&mut p, 19_000);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), None);
            assert!(!p.form().animating(at(19_000)));

            // Without the system's animations: there and gone at once.
            ANIMATIONS.with(|a| a.set(false));
            fail(&mut p, &why);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), Some(1.0));
            if alike {
                assert_eq!(rest(&p, panel, dpi), there);
            }
            assert!(!p.form().animating(at(19_000)));
            over(&mut p);
            assert_eq!(painted(&mut p, panel, dpi, "zzz"), None);
            assert!(!p.form().animating(at(19_000)));
            ANIMATIONS.with(|a| a.set(true));
        }
    }
}
