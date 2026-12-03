//! A small retained layout for form-like pages (UPS, NAS, About): a page builds a list of
//! elements each frame; painting and hit-testing both use that list, so they never disagree.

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
}

impl Probe {
    /// The sample nearest to x (within the area).
    pub fn nearest(&self, x: i32, y: i32) -> Option<&ProbePoint> {
        if !self.area.inflate(4).contains(x, y) {
            return None;
        }
        self.points
            .iter()
            .min_by(|a, b| (a.x - x as f32).abs().total_cmp(&(b.x - x as f32).abs()))
    }

    /// The sample nearest to x, wherever the pointer is vertically (linked charts).
    pub fn nearest_x(&self, x: i32) -> Option<&ProbePoint> {
        if x < self.area.x - 4 || x > self.area.right() + 4 {
            return None;
        }
        self.points
            .iter()
            .min_by(|a, b| (a.x - x as f32).abs().total_cmp(&(b.x - x as f32).abs()))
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

/// Chevrons (Segoe Fluent Icons).
pub const CHEVRON_DOWN: char = '\u{E70D}';
pub const CHEVRON_UP: char = '\u{E70E}';
pub const CHEVRON_RIGHT: char = '\u{E76C}';

// ---------------------------------------------------------------------------------------------
// Settings cards (doc §6, Windows 11 network settings): a header with the title and a status
// line, a seam, then either the settings as "label  value" rows with an Edit button, or the
// boxes to change them with Save / Cancel.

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
            v.push(El::Text(
                Rect::new(x + pad, y + s(12), w - 2 * pad - right, s(22)),
                title.into(),
                Font::CardTitle,
                Tone::Primary,
            ));
            v.push(El::Text(
                Rect::new(x + pad, y + s(36), w - 2 * pad - right, s(20)),
                text,
                Font::Caption,
                tone,
            ));
            y + s(66)
        }
        None => {
            v.push(El::Text(
                Rect::new(x + pad, y + s(15), w - 2 * pad - right, s(22)),
                title.into(),
                Font::CardTitle,
                Tone::Primary,
            ));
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

/// "label  value" rows (Windows 11 settings style); returns the y below them.
pub fn value_rows<H, F>(
    v: &mut Vec<El<H, F>>,
    x: i32,
    y: i32,
    w: i32,
    rows: &[(String, String, Tone)],
    dpi: u32,
) -> i32 {
    let s = |n| scale(n, dpi);
    let pad = s(m::CARD_PAD);
    let lw = label_w(w);
    let mut y = y + s(10);
    for (k, val, tone) in rows {
        v.push(El::Text(
            Rect::new(x + pad, y, lw - s(8), s(22)),
            k.clone(),
            Font::Body,
            Tone::Secondary,
        ));
        v.push(El::Text(
            Rect::new(x + pad + lw, y, w - 2 * pad - lw - s(110), s(22)),
            val.clone(),
            Font::Body,
            *tone,
        ));
        y += s(28);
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
    v.push(El::Text(
        Rect::new(x + pad, y + s(5), lw - s(8), s(22)),
        label.into(),
        Font::Body,
        Tone::Secondary,
    ));
    let r = Rect::new(x + pad + lw, y, box_w.min(w - 2 * pad - lw), s(32));
    v.push(El::Input(r, field, placeholder));
    r
}

/// A settings row with any controls: draws the label; returns the x of the value column.
pub fn row_label<H, F>(v: &mut Vec<El<H, F>>, x: i32, y: i32, w: i32, label: &str, dpi: u32) -> i32 {
    let s = |n| scale(n, dpi);
    let pad = s(m::CARD_PAD);
    let lw = label_w(w);
    v.push(El::Text(
        Rect::new(x + pad, y + s(5), lw - s(8), s(22)),
        label.into(),
        Font::Body,
        Tone::Secondary,
    ));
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
        for (ts, val) in &clip_points(&s.points, t0, t1, gap) {
            if last.is_some_and(|l| ts - l > gap) && !run.is_empty() {
                let r = std::mem::take(&mut run);
                if r.len() >= 2 {
                    v.push(El::Line(r, s.width, s.tone));
                }
            }
            run.push((px(*ts), py(*val)));
            last = Some(*ts);
        }
        if run.len() >= 2 {
            v.push(El::Line(run, s.width, s.tone));
        } else if let Some((x, y)) = run.first() {
            v.push(El::Dot(*x, *y, s.width * 1.5, s.tone, 1.0));
        }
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
        }
    }
}

pub fn viewport(panel: Rect, dpi: u32) -> Rect {
    let top = scale(m::FIRST_CARD_Y, dpi) - scale(4, dpi);
    Rect::new(panel.x, top, panel.w, (panel.bottom() - top).max(0))
}

impl<F: Copy + Eq + Hash> Form<F> {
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
        for e in els.iter().rev() {
            match e {
                El::Row(r, h, true) if r.contains(x, y) => return Hit::Do(*h),
                El::Zone(r, h) if r.contains(x, y) => return Hit::Do(*h),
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
    pub fn paint<H: Copy + PartialEq>(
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
        let f = self.draw(els, t, dpi, m, hover, pressed, placeholder);
        let mut f = f;
        f.translate(0, -self.scroll);
        out.append_clipped(f, viewport(panel, dpi));
        let active = self.grab.is_some() || matches!(hover, Some(Hit::Scrollbar));
        self.bar(panel, dpi, height).paint(out, self.scroll, active, t, dpi);
    }

    /// Paints a dialog's elements (window coordinates, no scrolling) over a dimmed page.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_modal<H: Copy + PartialEq>(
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
        widgets::scrim(out, panel, t);
        let saved = self.scroll;
        self.scroll = 0;
        let f = self.draw(els, t, dpi, m, hover, pressed, placeholder);
        self.scroll = saved;
        out.append(f);
    }

    /// The elements in content coordinates.
    #[allow(clippy::too_many_arguments)]
    fn draw<H: Copy + PartialEq>(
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
                El::Card(r) => widgets::card(&mut f, r, t, dpi),
                El::Text(r, text, font, tone) => f.text(r, text, font, color(t, tone), Align::Left),
                El::Para(r, text, font, tone) => f.paragraph(r, text, font, color(t, tone)),
                El::Button(r, h, label, primary, enabled) => {
                    widgets::button(&mut f, r, &label, primary, state(h, enabled), t, dpi)
                }
                El::Subtle(r, h, label, enabled) => {
                    widgets::subtle_button(&mut f, r, &label, state(h, enabled), t, dpi)
                }
                El::Icon(r, h, glyph, tip, enabled) => {
                    let st = state(h, enabled);
                    widgets::icon_button(&mut f, r, glyph, st, t, dpi);
                    if st == Interaction::Hover {
                        tips.push((r, tip));
                    }
                }
                El::Admin(r, h, label, enabled) => {
                    widgets::admin_button(&mut f, r, &label, state(h, enabled), t, dpi, m)
                }
                El::Clip(r) => f.clip(r),
                El::Toggle(r, h, on, enabled) => {
                    let hovered = hover.as_ref().is_some_and(|p| matches!(p, Hit::Do(x) if *x == h));
                    widgets::toggle(&mut f, r, if on { 1.0 } else { 0.0 }, hovered, !enabled, t, dpi)
                }
                El::Input(r, field, ph) => boxes.push((r, field, ph)),
                El::Fill(r, tone, alpha) => f.round_rect(r, s(2) as f32, color(t, tone), alpha, None),
                El::Line(points, w, tone) => f.stroke(points, w, color(t, tone), 1.0),
                El::Center(r, text, font, tone) => f.text(r, text, font, color(t, tone), Align::Center),
                El::Right(r, text, font, tone) => f.text(r, text, font, color(t, tone), Align::Right),
                El::Dot(x, y, r, tone, a) => f.circle(x, y, r, color(t, tone), a),
                El::Seam(r) => f.rect(r, t.win_bg, 1.0),
                El::Row(r, h, enabled) => {
                    let st = state(h, enabled);
                    let a = match st {
                        Interaction::Hover => 1.0,
                        Interaction::Pressed => 0.45,
                        _ => 0.0,
                    };
                    if a > 0.0 {
                        f.round_rect(r, s(6) as f32, t.btn_hover_bg, a, None);
                    }
                }
                El::Glyph(r, c, px, tone) => f.glyph(r, c, px, color(t, tone)),
                El::Trigger(r, h, label, open) => {
                    nlm_fluent::flyout::trigger(&mut f, r, &label, state(h, true), open, t, dpi)
                }
                El::Probe(p) => probes.push(*p),
                El::Danger(r, h, label, enabled, armed) => {
                    let st = state(h, enabled);
                    let base = t.status_err;
                    let fill = match st {
                        Interaction::Hover => nlm_fluent::color::lerp(base, 0xFFFFFF, 0.14),
                        Interaction::Pressed => nlm_fluent::color::lerp(base, 0x000000, 0.2),
                        _ => base,
                    };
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
                let target = probe_target(p, pt, dpi, m);
                let cur = self.glides[i].get_or_insert_with(|| target.clone());
                moving |= glide(cur, &target, k);
                let cur = cur.clone();
                paint_probe(&mut f, p, pt, &cur, t, dpi, m);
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
        f
    }

    /// Element under (x, y) in a dialog (window coordinates); outside the dialog: Area.
    pub fn hit_fixed<H: Copy>(&self, els: &[El<H, F>], x: i32, y: i32, dpi: u32) -> Hit<H, F> {
        let grow = scale(4, dpi);
        for e in els.iter().rev() {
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
                    if r.contains(x, y) =>
                {
                    return Hit::Do(*h)
                }
                El::Danger(r, h, _, true, _) if r.contains(x, y) => return Hit::Do(*h),
                El::Toggle(r, h, _, true) if r.inflate(grow).contains(x, y) => return Hit::Do(*h),
                El::Row(r, h, true) if r.contains(x, y) => return Hit::Do(*h),
                _ => {}
            }
        }
        Hit::Area
    }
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
            | El::Danger(r, ..) => mv(r),
            El::Dialog(_) | El::Clip(None) => {}
            El::Clip(Some(r)) => mv(r),
            El::Line(pts, ..) => pts.iter_mut().for_each(|p| p.1 += dy as f32),
            El::Dot(_, y, ..) => *y += dy as f32,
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
fn probe_box(pt: &ProbePoint, dpi: u32, m: &dyn Measure) -> (i32, i32) {
    let s = |v| scale(v, dpi);
    let w = pt
        .values
        .iter()
        .map(|v| m.text_width(&v.1, Font::Caption))
        .chain(std::iter::once(m.text_width(&pt.title, Font::Caption)))
        .max()
        .unwrap_or(0)
        + s(24);
    (w, s(12) + (pt.values.len() as i32 + 1) * s(20))
}

/// Where the read-out of `pt` belongs: the line, the box (right of the line, left of it near
/// the right edge) and the dots.
fn probe_target(p: &Probe, pt: &ProbePoint, dpi: u32, m: &dyn Measure) -> Glide {
    let s = |v| scale(v, dpi);
    let x = pt.x.round() as i32;
    let (w, h) = probe_box(pt, dpi, m);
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

fn paint_probe(f: &mut Frame, p: &Probe, pt: &ProbePoint, at: &Glide, t: &Theme, dpi: u32, m: &dyn Measure) {
    let s = |v| scale(v, dpi);
    let x = at.x.round() as i32;
    f.rect(Rect::new(x, p.area.y, 1.max(s(1)), p.area.h), t.text_secondary, 0.8);
    for ((_, _, tone), y) in pt.values.iter().zip(&at.ys) {
        f.circle(at.x, *y, s(5) as f32, t.card_bg, 1.0);
        f.circle(at.x, *y, s(4) as f32, color(t, *tone), 1.0);
    }
    let (w, h) = probe_box(pt, dpi, m);
    let r = Rect::new(at.bx.round() as i32, at.by.round() as i32, w, h);
    f.round_rect(r, s(6) as f32, t.card_bg, 0.96, Some((t.btn_border, 1.0)));
    f.text(
        Rect::new(r.x + s(12), r.y + s(6), w - s(16), s(20)),
        pt.title.clone(),
        Font::Caption,
        t.text_secondary,
        Align::Left,
    );
    for (i, (_, text, tone)) in pt.values.iter().enumerate() {
        f.text(
            Rect::new(r.x + s(12), r.y + s(6) + (i as i32 + 1) * s(20), w - s(16), s(20)),
            text.clone(),
            Font::Caption,
            if *tone == Tone::Secondary {
                t.text_primary
            } else {
                color(t, *tone)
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
        let (els, h) = self.build(panel, dpi, m);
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
                }],
            );
            v.iter().filter(|e| matches!(e, El::Line(..))).count()
        };
        assert_eq!(lines((0..7).map(|i| (i * 600, 50.0)).collect()), 1);
        assert_eq!(lines(vec![(0, 1.0), (600, 1.0), (3000, 1.0), (3600, 1.0)]), 2);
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
}
