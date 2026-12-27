//! The always-on-top reminder shown while a UPS shutdown counts down.
//!
//! Layout, texts, the colour cycle and the time correction are platform-neutral and build a
//! [`Frame`]; the Win32 part only hosts it.

use crate::text::{tr, Lang};
use crate::ups::line_count;
use nlm_core::ups::{CountdownReason, StopAction, UpsLink, UpsStatus};
use nlm_fluent::color::{lerp, Rgb};
use nlm_fluent::frame::{Align, Font, Frame, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::theme::Theme;
use nlm_fluent::widgets::{self, Hovers, Interaction};
use nlm_fluent::Rect;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The service's value moves the displayed time only when they differ by more than this.
const CORRECT_BEYOND: Duration = Duration::from_millis(250);
/// After an accepted command the window waits for the status that closes it; a countdown
/// still reported this long afterwards is a new state, and the buttons work again.
const ACCEPTED_HOLD: Duration = Duration::from_secs(3);
/// A command not answered after this long has failed. The link answers within 15 s
/// (`link::COUNTDOWN_REPLY`); this is for when it does not.
const PENDING_MAX: Duration = Duration::from_secs(20);
/// After the window appears, presses on its buttons do nothing for this long: it comes up
/// unasked in the middle of the screen, where a click meant for something else may land.
const PRESS_GUARD: Duration = Duration::from_millis(500);
/// The longest reason kept from a service answer, in characters.
const REASON_MAX: usize = 160;

/// The two buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Cancel the countdown.
    Cancel,
    /// Run the action now.
    Now,
}

/// A button's command. The number tells its answer from the answers to every other command,
/// of this window or an earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub kind: Kind,
    pub id: u64,
}

static NEXT_COMMAND: AtomicU64 = AtomicU64::new(1);

/// Why a button's command did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No connection to the service.
    Unreachable,
    /// The service did not answer in time.
    NoReply,
    /// Cancel: the action had already started or run.
    TooLate,
    /// Now: the action is already running.
    Running,
    /// Now: the action could not be started; the countdown goes on.
    NotStarted,
    /// The service is stopping.
    Stopping,
    /// The countdown had ended or was cancelled before the command arrived.
    Over,
    /// The service's own words.
    Other(String),
}

impl Failure {
    /// The reason in an error answer of the service.
    pub fn from_service(message: &str) -> Self {
        // The service has no constants for its messages: the test
        // `service_answers_become_reasons` names the line each of these comes from.
        let low = message.to_ascii_lowercase();
        let known = [
            ("too late", Failure::TooLate),
            ("already running", Failure::Running),
            ("could not be started", Failure::NotStarted),
            ("service is stopping", Failure::Stopping),
            ("no shutdown countdown", Failure::Over),
            ("countdown is over", Failure::Over),
        ];
        if let Some((_, f)) = known.into_iter().find(|(part, _)| low.contains(part)) {
            return f;
        }
        // Text from outside this program: no control characters and nothing that reorders
        // or hides text (the notification center's rules), one line, at most `REASON_MAX`
        // characters. It may come out empty.
        let clean = nlm_core::notification::sanitize(message, false);
        let line = clean.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = line.trim_end_matches(['.', '。', ' ']);
        if line.chars().count() <= REASON_MAX {
            return Failure::Other(line.to_string());
        }
        let cut = nlm_core::notification::truncate_chars(line, REASON_MAX - 1);
        Failure::Other(format!("{}…", cut.trim_end()))
    }
}

/// When the countdown ends, on this program's monotonic clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct Deadline {
    at: Option<Instant>,
}

impl Deadline {
    /// The service said `remaining_ms` were left at `received`. Returns whether the deadline
    /// moved (the first value, or more than 250 ms apart).
    pub fn sync(&mut self, remaining_ms: u64, received: Instant) -> bool {
        let target = received + Duration::from_millis(remaining_ms);
        let apart = |at: Instant| {
            if at > target {
                at - target
            } else {
                target - at
            }
        };
        if self.at.is_some_and(|at| apart(at) <= CORRECT_BEYOND) {
            return false;
        }
        self.at = Some(target);
        true
    }

    /// Time left at `now`; zero once the deadline has passed.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.at.map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
    }
}

/// "12.345": seconds with three decimals.
pub fn seconds_text(remaining: Duration) -> String {
    let ms = remaining.as_millis();
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// The colour of the seconds: bright red on a whole second, the theme's red half-way, a
/// cosine in between; the theme's red when Windows' animations are turned off.
pub fn seconds_color(t: &Theme, remaining: Duration, animations: bool) -> Rgb {
    if !animations {
        return t.status_err;
    }
    let phase = remaining.subsec_nanos() as f32 / 1e9;
    let hot = 0.5 + 0.5 * (phase * std::f32::consts::TAU).cos();
    lerp(t.status_err, t.countdown_hot(), hot)
}

/// Where everything is, in physical pixels of the window.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub w: i32,
    pub h: i32,
    pub title: Rect,
    /// One cell per character of the seconds.
    pub cells: Vec<(Rect, char)>,
    pub unit: Rect,
    pub track: Rect,
    pub why: Rect,
    pub val: Option<Rect>,
    pub fail: Option<Rect>,
    pub footer: Rect,
    pub cancel: Rect,
    pub now: Rect,
}

struct Words {
    unit: &'static str,
    cancel: &'static str,
    now: &'static str,
}

fn words(l: Lang, a: StopAction) -> Words {
    let w = |unit, cancel, now| Words { unit, cancel, now };
    match (l, a) {
        (Lang::Zh, StopAction::Shutdown) => w("秒後關機", "取消關機", "立刻關機"),
        (Lang::Zh, StopAction::Hibernate) => w("秒後休眠", "取消休眠", "立刻休眠"),
        (Lang::Zh, StopAction::Sleep) => w("秒後睡眠", "取消睡眠", "立刻睡眠"),
        (Lang::En, StopAction::Shutdown) => w("s until shutdown", "Cancel shutdown", "Shut down now"),
        (Lang::En, StopAction::Hibernate) => w("s until hibernation", "Cancel hibernation", "Hibernate now"),
        (Lang::En, StopAction::Sleep) => w("s until sleep", "Cancel sleep", "Sleep now"),
        (Lang::Ja, StopAction::Shutdown) => w("秒後にシャットダウン", "シャットダウンを中止", "今すぐシャットダウン"),
        (Lang::Ja, StopAction::Hibernate) => w("秒後に休止状態", "休止状態を中止", "今すぐ休止状態"),
        (Lang::Ja, StopAction::Sleep) => w("秒後にスリープ", "スリープを中止", "今すぐスリープ"),
    }
}

struct Copy {
    title: &'static str,
    words: Words,
    why: &'static str,
    val: Option<String>,
    fail: Option<String>,
}

/// The reminder's content and state.
pub struct Alert {
    pub lang: Lang,
    status: UpsStatus,
    utc_offset: i64,
    deadline: Deadline,
    /// The longest time left seen (the full bar).
    total: Duration,
    /// Digits before the decimal point kept free, so a digit less moves nothing.
    digits: usize,
    hover: Option<Kind>,
    pressed: Option<Kind>,
    /// When the window appeared (`None`: long ago), for [`PRESS_GUARD`].
    shown: Option<Instant>,
    /// Which countdown this is ([`Feed`] numbers them).
    run: u64,
    /// Sent, not answered yet.
    pending: Option<Command>,
    /// When `pending` was sent.
    sent: Option<Instant>,
    /// When the service accepted a command.
    accepted: Option<Instant>,
    failure: Option<(Kind, Failure)>,
    hovers: Hovers,
    out: Vec<Command>,
}

impl Alert {
    /// The reminder for `st`, received at `received`; `None` when nothing counts down.
    /// `utc_offset`: seconds east of UTC, for the time of the last reading.
    pub fn new(lang: Lang, st: &UpsStatus, received: Instant, utc_offset: i64) -> Option<Self> {
        st.countdown?;
        let mut a = Alert {
            lang,
            status: UpsStatus::default(),
            utc_offset,
            deadline: Deadline::default(),
            total: Duration::ZERO,
            digits: 1,
            hover: None,
            pressed: None,
            shown: Some(received),
            run: 0,
            pending: None,
            sent: None,
            accepted: None,
            failure: None,
            hovers: Hovers::default(),
            out: Vec::new(),
        };
        a.status(st, received);
        Some(a)
    }

    /// The window is on the screen since `now`. Until this is called, the time of the status
    /// the reminder was made for is taken.
    pub fn shown_at(&mut self, now: Instant) {
        self.shown = Some(now);
    }

    /// The same reminder, for countdown number `run`.
    pub fn with_run(mut self, run: u64) -> Self {
        self.run = run;
        self
    }

    /// A status of countdown number `run`. Another number than before: the earlier countdown
    /// ended and this one began without the window hearing of it, so nothing of the earlier
    /// one is kept (its length, the command it waited for, its failure). The window is the
    /// same: the pointer stays where it is and the time it appeared is not counted again. False: the countdown is over and the window goes.
    pub fn follow(&mut self, run: u64, st: &UpsStatus, received: Instant) -> bool {
        if run != self.run {
            let Some(fresh) = Alert::new(self.lang, st, received, self.utc_offset) else {
                return false;
            };
            let earlier = std::mem::replace(self, fresh.with_run(run));
            self.hover = earlier.hover;
            self.hovers = earlier.hovers;
            self.shown = earlier.shown;
            return true;
        }
        self.status(st, received)
    }

    /// A status from the service, received at `received`. False: the countdown is over and
    /// the window goes.
    pub fn status(&mut self, st: &UpsStatus, received: Instant) -> bool {
        let Some(c) = st.countdown else {
            return false;
        };
        // A service from before `remaining_ms` sends 0 there.
        let ms = if c.remaining_ms == 0 {
            c.remaining_secs.saturating_mul(1000)
        } else {
            c.remaining_ms
        };
        self.deadline.sync(ms, received);
        let left = self.deadline.remaining(received);
        self.total = self.total.max(left);
        self.digits = self.digits.max(left.as_secs().to_string().len());
        self.status = UpsStatus {
            events: Vec::new(),
            ..st.clone()
        };
        if self
            .accepted
            .is_some_and(|t| received.saturating_duration_since(t) > ACCEPTED_HOLD)
        {
            self.accepted = None;
        }
        self.expire(received);
        true
    }

    /// Gives up a command that was not answered within [`PENDING_MAX`]: the buttons work
    /// again and the window says that no answer came. Its answer is not taken any more.
    /// Looked at with every status and every frame, so it needs nothing from the link
    /// thread.
    fn expire(&mut self, now: Instant) {
        let late = self
            .sent
            .is_some_and(|t| now.saturating_duration_since(t) >= PENDING_MAX);
        if let Some(Command { kind, .. }) = self.pending.filter(|_| late) {
            self.pending = None;
            self.sent = None;
            self.failure = Some((kind, Failure::NoReply));
        }
    }

    /// The answer to command `id`. Ignored unless that is the command waited for.
    pub fn reply(&mut self, id: u64, result: Result<(), Failure>, now: Instant) {
        let Some(Command { kind, .. }) = self.pending.filter(|c| c.id == id) else {
            return;
        };
        self.pending = None;
        self.sent = None;
        match result {
            Ok(()) => self.accepted = Some(now),
            Err(f) => self.failure = Some((kind, f)),
        }
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        self.deadline.remaining(now)
    }

    /// Frames are wanted while the seconds run or a button fades.
    pub fn animating(&self, now: Instant) -> bool {
        // While an answer is waited for, too: a frame is what gives it up (`expire`).
        !self.remaining(now).is_zero() || self.pending.is_some() || self.hovers.animating(now)
    }

    /// What the buttons asked for since the last call.
    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.out)
    }

    fn enabled(&self) -> bool {
        self.pending.is_none() && self.accepted.is_none()
    }

    fn action(&self) -> StopAction {
        self.status.countdown.map(|c| c.action).unwrap_or_default()
    }

    fn reason(&self) -> CountdownReason {
        self.status.countdown.map(|c| c.reason).unwrap_or_default()
    }

    fn copy(&self) -> Copy {
        let l = self.lang;
        let lost = self.reason() == CountdownReason::LinkLost;
        let connected = self.status.link == UpsLink::Connected;
        let title = if lost {
            tr(l, "停電期間失去 UPS 連線", "UPS connection lost during a power cut")
        } else {
            tr(l, "UPS 電量不足", "UPS battery low")
        };
        let why = if lost {
            tr(
                l,
                "已超過 60 秒無法讀取 UPS，最後狀態為電池供電。",
                "The UPS could not be read for more than 60 seconds; its last state was on battery.",
            )
        } else if !connected {
            tr(
                l,
                "UPS 連線已中斷，倒數繼續進行。",
                "The connection to the UPS is lost; the countdown goes on.",
            )
        } else if self.status.values.as_ref().is_some_and(|v| v.flag("FSD")) {
            tr(
                l,
                "NUT 伺服器要求關機（FSD）。",
                "The NUT server asked for a shutdown (FSD).",
            )
        } else {
            tr(
                l,
                "市電中斷，電量或剩餘時間低於設定值。",
                "Mains power is out; the charge or the time left is below the set limit.",
            )
        };
        let words = words(l, self.action());
        let fail = self.failure.as_ref().map(|(kind, f)| {
            let label = match kind {
                Kind::Cancel => words.cancel,
                Kind::Now => words.now,
            };
            failure_text(l, *kind, label, self.action(), f)
        });
        Copy {
            title,
            words,
            why,
            val: self.reading(lost || !connected),
            fail,
        }
    }

    /// "電量 28%，剩餘約 7 分鐘"; `stale`: the UPS cannot be read now, so with the time.
    fn reading(&self, stale: bool) -> Option<String> {
        let l = self.lang;
        let v = self.status.values.as_ref()?;
        let charge = v.battery_charge.map(|c| match l {
            Lang::Zh => format!("電量 {c:.0}%"),
            Lang::En => format!("charge {c:.0}%"),
            Lang::Ja => format!("充電 {c:.0}%"),
        });
        let left = v.runtime().map(|(secs, _)| {
            let (n, minutes) = if secs < 60.0 {
                (secs.max(0.0).round(), false)
            } else {
                ((secs / 60.0).round(), true)
            };
            match (l, minutes) {
                (Lang::Zh, true) => format!("剩餘約 {n:.0} 分鐘"),
                (Lang::Zh, false) => format!("剩餘約 {n:.0} 秒"),
                (Lang::En, true) => format!("about {n:.0} min left"),
                (Lang::En, false) => format!("about {n:.0} s left"),
                (Lang::Ja, true) => format!("残り約 {n:.0} 分"),
                (Lang::Ja, false) => format!("残り約 {n:.0} 秒"),
            }
        });
        let parts: Vec<String> = [charge, left].into_iter().flatten().collect();
        if parts.is_empty() {
            return None;
        }
        let body = parts.join(match l {
            Lang::Zh => "，",
            Lang::En => ", ",
            Lang::Ja => "、",
        });
        let Some(at) = self.status.updated_at.filter(|_| stale) else {
            // A sentence of its own: English starts with a capital.
            let mut c = body.chars();
            return Some(match c.next() {
                Some(first) => first.to_uppercase().chain(c).collect(),
                None => body,
            });
        };
        let clock = clock(at, self.utc_offset);
        Some(match l {
            Lang::Zh => format!("最後讀數（{clock}）：{body}"),
            Lang::En => format!("Last reading ({clock}): {body}"),
            Lang::Ja => format!("最後の読み取り（{clock}）：{body}"),
        })
    }

    /// Where everything is when `remaining` is left.
    pub fn layout(&self, dpi: u32, ms: &dyn Measure, remaining: Duration) -> Layout {
        self.layout_of(&self.copy(), dpi, ms, remaining)
    }

    fn layout_of(&self, c: &Copy, dpi: u32, ms: &dyn Measure, remaining: Duration) -> Layout {
        let s = |v| scale(v, dpi);
        let w = s(WIDTH);
        let (x, cw) = (s(PAD_X), w - 2 * s(PAD_X));
        let mut y = s(20);

        let title = Rect::new(x, y, cw, line_count(ms, c.title, Font::Section, cw) * s(25));
        y = title.bottom() + s(12);

        // The seconds: one cell per character, every digit as wide as the widest one, so
        // nothing depends on the font having equal-width digits.
        let digit_w = ('0'..='9')
            .map(|d| ms.text_width(d.encode_utf8(&mut [0; 4]), Font::Display))
            .max()
            .unwrap_or(0);
        let dot_w = ms.text_width(".", Font::Display);
        let unit_w = ms.text_width(c.words.unit, Font::CardTitle);
        let text = seconds_text(remaining);
        let int_len = text.find('.').unwrap_or(text.len());
        let digits = self.digits.max(int_len);
        let row_w = (digits as i32 + 3) * digit_w + dot_w + s(8) + unit_w;
        let x0 = ((w - row_w) / 2).max(0);
        let row_h = s(56);
        let mut cx = x0 + (digits - int_len) as i32 * digit_w;
        let mut cells = Vec::with_capacity(text.len());
        for ch in text.chars() {
            let cw = if ch == '.' { dot_w } else { digit_w };
            cells.push((Rect::new(cx, y, cw, row_h), ch));
            cx += cw;
        }
        // The unit sits on the digits' baseline (17 px below their centre line at 56 / 15 px).
        let unit = Rect::new(cx + s(8), y + row_h / 2 + s(17) - s(10), unit_w, s(20));
        y += row_h + s(16);

        let track = Rect::new(x, y, cw, s(4));
        y = track.bottom() + s(14);

        let why = Rect::new(x, y, cw, line_count(ms, c.why, Font::Body, cw) * s(20));
        y = why.bottom();
        let val = c.val.as_ref().map(|v| {
            let r = Rect::new(x, y + s(4), cw, line_count(ms, v, Font::Body, cw) * s(20));
            y = r.bottom();
            r
        });
        let fail = c.fail.as_ref().map(|t| {
            let indent = s(22);
            let fw = cw - indent;
            let r = Rect::new(x + indent, y + s(10), fw, line_count(ms, t, Font::Caption, fw) * s(18));
            y = r.bottom();
            r
        });
        y += s(20);

        let footer = Rect::new(0, y, w, s(62));
        let label_w = |t: &str| ms.text_width(t, Font::Body) + s(24);
        let bw = label_w(c.words.cancel).max(label_w(c.words.now)).max(s(120));
        let gap = s(8);
        let bx = (w - 2 * bw - gap) / 2;
        let by = footer.y + s(16);
        Layout {
            w,
            h: footer.bottom(),
            title,
            cells,
            unit,
            track,
            why,
            val,
            fail,
            footer,
            cancel: Rect::new(bx, by, bw, s(m::BUTTON_H)),
            now: Rect::new(bx + bw + gap, by, bw, s(m::BUTTON_H)),
        }
    }

    /// The window's client size.
    pub fn size(&self, dpi: u32, ms: &dyn Measure) -> (i32, i32) {
        let l = self.layout(dpi, ms, Duration::ZERO);
        (l.w, l.h)
    }

    fn hit(&self, x: i32, y: i32, dpi: u32, ms: &dyn Measure) -> Option<Kind> {
        let l = self.layout(dpi, ms, Duration::ZERO);
        if l.cancel.contains(x, y) {
            Some(Kind::Cancel)
        } else if l.now.contains(x, y) {
            Some(Kind::Now)
        } else {
            None
        }
    }

    /// Pressing here moves the window: anywhere but the buttons.
    pub fn drag_region(&self, x: i32, y: i32, dpi: u32, ms: &dyn Measure) -> bool {
        self.hit(x, y, dpi, ms).is_none()
    }

    pub fn mouse_move(&mut self, x: i32, y: i32, dpi: u32, ms: &dyn Measure) -> bool {
        let h = self.hit(x, y, dpi, ms);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// The pointer left the window: a held button is let go, as on every other control.
    pub fn mouse_leave(&mut self) -> bool {
        let held = self.pressed.take().is_some();
        self.hover.take().is_some() || held
    }

    /// The pointer was taken away while a button was held: no release comes for that press,
    /// and a later release without a press of its own must not act. Returns whether a
    /// button was held.
    pub fn capture_lost(&mut self) -> bool {
        self.pressed.take().is_some()
    }

    /// A press right after the window appeared ([`PRESS_GUARD`]) presses nothing, so its
    /// release does nothing either, whenever it comes. The buttons look as always.
    pub fn mouse_down(&mut self, x: i32, y: i32, dpi: u32, ms: &dyn Measure, now: Instant) -> bool {
        self.hover = self.hit(x, y, dpi, ms);
        let guarded = self
            .shown
            .is_some_and(|t| now.saturating_duration_since(t) < PRESS_GUARD);
        self.pressed = self.hover.filter(|_| self.enabled() && !guarded);
        self.pressed.is_some()
    }

    /// A button acts when the pointer is released on the button it was pressed on: only
    /// after a press this window took ([`Alert::mouse_down`]) and still holds.
    pub fn mouse_up(&mut self, x: i32, y: i32, dpi: u32, ms: &dyn Measure, now: Instant) -> bool {
        self.hover = self.hit(x, y, dpi, ms);
        let Some(k) = self.pressed.take() else {
            return false;
        };
        if self.hover == Some(k) && self.enabled() {
            let command = Command {
                kind: k,
                id: NEXT_COMMAND.fetch_add(1, Ordering::Relaxed),
            };
            self.pending = Some(command);
            self.sent = Some(now);
            self.failure = None;
            self.out.push(command);
        }
        true
    }

    /// The window's content at `now`. `animations`: Windows' animation effects are on.
    pub fn paint(&mut self, dpi: u32, t: &Theme, ms: &dyn Measure, now: Instant, animations: bool) -> Frame {
        let s = |v| scale(v, dpi);
        self.expire(now);
        let remaining = self.remaining(now);
        let c = self.copy();
        let l = self.layout_of(&c, dpi, ms, remaining);
        let mut f = Frame::default();
        f.rect(Rect::new(0, 0, l.w, l.h), t.card_bg, 1.0);
        f.rect(l.footer, t.footer_bg(), 1.0);

        if l.title.h > s(25) {
            f.paragraph(l.title, c.title, Font::Section, t.text_primary);
        } else {
            f.text(l.title, c.title, Font::Section, t.text_primary, Align::Left);
        }

        let color = seconds_color(t, remaining, animations);
        for (r, ch) in &l.cells {
            f.text(*r, ch.to_string(), Font::Display, color, Align::Center);
        }
        f.text(l.unit, c.words.unit, Font::CardTitle, t.text_primary, Align::Left);

        let radius = s(m::RADIUS_INDICATOR) as f32;
        f.round_rect(l.track, radius, t.divider, 1.0, None);
        let part = if self.total.is_zero() {
            0.0
        } else {
            (remaining.as_secs_f64() / self.total.as_secs_f64()).clamp(0.0, 1.0)
        };
        let fill = (l.track.w as f64 * part).round() as i32;
        if fill > 0 {
            f.round_rect(Rect { w: fill, ..l.track }, radius, t.status_err, 1.0, None);
        }

        let para = |f: &mut Frame, r: Rect, text: &str, font: Font, line: i32, color: Rgb| {
            if r.h > line {
                f.paragraph(r, text, font, color);
            } else {
                f.text(r, text, font, color, Align::Left);
            }
        };
        para(&mut f, l.why, c.why, Font::Body, s(20), t.text_secondary);
        if let (Some(r), Some(v)) = (l.val, &c.val) {
            para(&mut f, r, v, Font::Body, s(20), t.text_secondary);
        }
        if let (Some(r), Some(text)) = (l.fail, &c.fail) {
            f.glyph(Rect::new(l.why.x, r.y, s(18), s(18)), WARNING, 14, t.status_warn);
            para(&mut f, r, text, Font::Caption, s(18), t.status_warn);
        }

        let enabled = self.enabled();
        for (kind, rect, label, primary) in [
            (Kind::Cancel, l.cancel, c.words.cancel, true),
            (Kind::Now, l.now, c.words.now, false),
        ] {
            let state = if !enabled {
                Interaction::Disabled
            } else if self.pressed == Some(kind) {
                Interaction::Pressed
            } else if self.hover == Some(kind) {
                Interaction::Hover
            } else {
                Interaction::Normal
            };
            let key = if kind == Kind::Cancel { "cancel" } else { "now" };
            let hover = self.hovers.amount(key, enabled && self.hover == Some(kind), now);
            widgets::button_with(&mut f, rect, label, primary, state, hover, t, dpi);
        }
        f
    }
}

/// Window width and side padding in design pixels (the model's 420 and 24).
const WIDTH: i32 = 420;
const PAD_X: i32 = 24;
/// Segoe Fluent Icons "Warning".
const WARNING: char = '\u{E7BA}';

/// The time of day (HH:MM:SS) at `at` (seconds since 1970, UTC) in a zone `utc_offset`
/// seconds east of UTC. Both are reduced to a day first, so no value overflows.
fn clock(at: i64, utc_offset: i64) -> String {
    const DAY: i64 = 86_400;
    let t = (at.rem_euclid(DAY) + utc_offset.rem_euclid(DAY)) % DAY;
    format!("{:02}:{:02}:{:02}", t / 3600, t % 3600 / 60, t % 60)
}

/// "取消關機失敗：無法連線到 NasLanManager 服務。倒數仍在進行。" The reason is worded for the
/// button that was pressed.
fn failure_text(l: Lang, kind: Kind, label: &str, action: StopAction, f: &Failure) -> String {
    let running = || tr(l, "動作已在執行中。", "the action is already running.");
    let reason: String = match f {
        Failure::Unreachable => tr(
            l,
            "無法連線到 NasLanManager 服務。",
            "the NasLanManager service cannot be reached.",
        )
        .into(),
        Failure::NoReply => tr(l, "服務沒有回應。", "the service did not answer.").into(),
        Failure::TooLate | Failure::Running if kind == Kind::Now => running().into(),
        Failure::TooLate | Failure::Running => tr(
            l,
            "動作已開始執行，無法取消。",
            "the action has already started and cannot be cancelled.",
        )
        .into(),
        Failure::NotStarted => tr(
            l,
            "動作未能開始，倒數繼續。",
            "the action could not be started; the countdown goes on.",
        )
        .into(),
        Failure::Stopping => tr(l, "服務正在停止。", "the service is stopping.").into(),
        Failure::Over => tr(l, "倒數已結束或已取消。", "the countdown has ended or was cancelled.").into(),
        // Nothing to show: "failed.", not "failed: .".
        Failure::Other(text) if text.is_empty() => {
            return match l {
                Lang::Zh => format!("{label}失敗。"),
                Lang::En => format!("{label} failed."),
                Lang::Ja => format!("{}。", failure_head_ja(kind, action)),
            };
        }
        Failure::Other(text) => match l {
            Lang::En => format!("{text}."),
            _ => format!("{text}。"),
        },
    };
    // Only where it is known: after these the countdown is still running. Words of the
    // service that are not known here stand alone.
    let goes_on = matches!(f, Failure::Unreachable | Failure::NoReply);
    match l {
        Lang::Zh => format!("{label}失敗：{reason}{}", if goes_on { "倒數仍在進行。" } else { "" }),
        Lang::En => format!(
            "{label} failed: {reason}{}",
            if goes_on { " The countdown goes on." } else { "" }
        ),
        Lang::Ja => {
            let head = failure_head_ja(kind, action);
            format!(
                "{head}：{reason}{}",
                if goes_on {
                    "カウントダウンは続行します。"
                } else {
                    ""
                }
            )
        }
    }
}

fn failure_head_ja(kind: Kind, action: StopAction) -> String {
    let act = words_action_ja(action);
    match kind {
        Kind::Cancel => format!("{act}を中止できませんでした"),
        Kind::Now => format!("今すぐ{act}を実行できませんでした"),
    }
}

fn words_action_ja(a: StopAction) -> &'static str {
    match a {
        StopAction::Shutdown => "シャットダウン",
        StopAction::Hibernate => "休止状態",
        StopAction::Sleep => "スリープ",
    }
}

/// What the UI thread does about the reminder window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Open,
    /// The window exists: hand it the new status and answers.
    Update,
    Close,
}

/// What the service link has for the reminder window: the newest status while a countdown
/// runs, and the answers to the buttons' commands. Filled on the link thread, read on the UI
/// thread.
#[derive(Debug)]
pub struct Feed {
    status: Option<(UpsStatus, Instant)>,
    /// The number of the countdown in `status`: one more each time a countdown begins.
    run: u64,
    replies: Vec<(u64, Result<(), Failure>, Instant)>,
}

impl Feed {
    pub const fn new() -> Self {
        Feed {
            status: None,
            run: 0,
            replies: Vec::new(),
        }
    }

    /// A status arrived at `received` (`None`: the connection to the service is lost).
    /// Returns whether the UI thread has anything to do: a countdown runs, or one just went.
    pub fn publish(&mut self, st: Option<&UpsStatus>, received: Instant) -> bool {
        let was = self.status.is_some();
        self.status = st.filter(|s| s.countdown.is_some()).map(|s| {
            let lean = UpsStatus {
                events: Vec::new(),
                ..s.clone()
            };
            (lean, received)
        });
        if self.status.is_none() {
            self.replies.clear();
        } else if !was {
            self.run += 1;
        }
        was || self.status.is_some()
    }

    /// The newest status, when it arrived and the countdown's number, while one runs.
    pub fn counting(&self) -> Option<(UpsStatus, Instant, u64)> {
        self.status.clone().map(|(st, at)| (st, at, self.run))
    }

    /// The answer to command `id`, for the window.
    pub fn reply(&mut self, id: u64, result: Result<(), Failure>, at: Instant) {
        if self.status.is_some() {
            self.replies.push((id, result, at));
        }
    }

    pub fn take_replies(&mut self) -> Vec<(u64, Result<(), Failure>, Instant)> {
        std::mem::take(&mut self.replies)
    }

    /// What to do, given whether the window is `shown`.
    pub fn step(&self, shown: bool) -> Step {
        match (shown, self.status.is_some()) {
            (false, false) => Step::Nothing,
            (false, true) => Step::Open,
            (true, true) => Step::Update,
            (true, false) => Step::Close,
        }
    }
}

/// The window itself (UI thread) and what the link thread hands it.
#[cfg(windows)]
pub mod host {
    use super::{Alert, Failure, Feed, Step};
    use nlm_core::ups::UpsStatus;
    use nlm_fluent::frame::{Frame, Measure};
    use nlm_fluent::win::{self, App, EventCx, PaintCx};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Mutex, MutexGuard};
    use std::time::Instant;
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    static FEED: Mutex<Feed> = Mutex::new(Feed::new());
    /// The reminder window (0: none). Only the UI thread opens and closes it.
    static WINDOW: AtomicIsize = AtomicIsize::new(0);

    fn feed() -> MutexGuard<'static, Feed> {
        FEED.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Link thread: a UPS status arrived, or (`None`) the connection to the service is lost.
    /// The UI thread hears of it only while a countdown runs or when one just ended.
    pub fn publish(st: Option<&UpsStatus>) {
        let tell = feed().publish(st, Instant::now());
        if tell {
            crate::tray::post_countdown();
        }
    }

    /// Link thread: the answer to command `id`.
    pub fn reply(id: u64, result: Result<(), Failure>) {
        feed().reply(id, result, Instant::now());
        crate::tray::post_countdown();
    }

    /// UI thread (the tray window's message): opens, updates or closes the window.
    pub fn sync() {
        let h = WINDOW.load(Ordering::Acquire);
        let shown = h != 0 && win::is_open(h);
        let step = feed().step(shown);
        match step {
            Step::Nothing => {}
            Step::Update => win::wake(h),
            Step::Close => {
                WINDOW.store(0, Ordering::Release);
                win::close(h);
            }
            Step::Open => {
                let (status, _answers_for_an_earlier_window) = {
                    let mut f = feed();
                    (f.counting(), f.take_replies())
                };
                let Some((st, at, run)) = status else { return };
                let Some(mut alert) = Alert::new(crate::tray::lang(), &st, at, utc_offset()) else {
                    return;
                };
                alert.shown_at(Instant::now());
                let window = Window {
                    alert: alert.with_run(run),
                    #[cfg(debug_assertions)]
                    preview: None,
                };
                if let Some(h) = win::open_alert(Box::new(window)) {
                    WINDOW.store(h, Ordering::Release);
                }
            }
        }
    }

    /// Seconds east of UTC for the current local time zone.
    fn utc_offset() -> i64 {
        let mut tz = TIME_ZONE_INFORMATION::default();
        // SAFETY: valid out pointer.
        let id = unsafe { GetTimeZoneInformation(&mut tz) };
        let bias = tz.Bias + if id == 2 { tz.DaylightBias } else { tz.StandardBias };
        -(bias as i64) * 60
    }

    /// How a preview differs (debug builds only): nothing is sent anywhere.
    #[cfg(debug_assertions)]
    struct Preview {
        dark: Option<bool>,
        fail: bool,
    }

    struct Window {
        alert: Alert,
        #[cfg(debug_assertions)]
        preview: Option<Preview>,
    }

    impl Window {
        /// Sends what the buttons asked for.
        fn flush(&mut self, now: Instant) {
            for command in self.alert.take_commands() {
                #[cfg(debug_assertions)]
                if let Some(p) = &self.preview {
                    eprintln!("preview: {:?} pressed (nothing is sent)", command.kind);
                    let answer = if p.fail { Err(Failure::Unreachable) } else { Ok(()) };
                    self.alert.reply(command.id, answer, now);
                    continue;
                }
                let _ = now;
                crate::link::send_countdown(command);
            }
        }

        /// A preview: fed by nobody. Never in a release build.
        fn previewing(&self) -> bool {
            #[cfg(debug_assertions)]
            return self.preview.is_some();
            #[cfg(not(debug_assertions))]
            false
        }

        /// The theme a preview asked for.
        fn forced_dark(&self) -> Option<bool> {
            #[cfg(debug_assertions)]
            return self.preview.as_ref().and_then(|v| v.dark);
            #[cfg(not(debug_assertions))]
            None
        }
    }

    impl App for Window {
        fn title(&self) -> String {
            "NasLanManager".into()
        }

        fn paint(&mut self, p: &PaintCx) -> Frame {
            let theme = match self.forced_dark() {
                Some(dark) => nlm_fluent::theme::Theme::new(dark, p.theme.accent),
                None => *p.theme,
            };
            self.alert.paint(p.dpi, &theme, p.measure, p.now, p.animations)
        }

        fn size(&self, dpi: u32, measure: &dyn Measure) -> Option<(i32, i32)> {
            Some(self.alert.size(dpi, measure))
        }

        fn drag_region(&self, x: i32, y: i32, e: &EventCx) -> bool {
            self.alert.drag_region(x, y, e.dpi, e.measure)
        }

        fn mouse_move(&mut self, x: i32, y: i32, e: &EventCx) -> bool {
            self.alert.mouse_move(x, y, e.dpi, e.measure)
        }

        fn mouse_down(&mut self, x: i32, y: i32, e: &EventCx) -> bool {
            self.alert.mouse_down(x, y, e.dpi, e.measure, e.now)
        }

        fn mouse_up(&mut self, x: i32, y: i32, e: &EventCx) -> bool {
            let r = self.alert.mouse_up(x, y, e.dpi, e.measure, e.now);
            self.flush(e.now);
            r
        }

        fn mouse_leave(&mut self) -> bool {
            self.alert.mouse_leave()
        }

        fn capture_lost(&mut self) -> bool {
            self.alert.capture_lost()
        }

        fn animating(&self, now: Instant) -> bool {
            self.alert.animating(now)
        }

        fn poll(&mut self) -> bool {
            if self.previewing() {
                return false;
            }
            self.alert.lang = crate::tray::lang();
            let (status, answers) = {
                let mut f = feed();
                (f.counting(), f.take_replies())
            };
            if let Some((st, at, run)) = status {
                self.alert.follow(run, &st, at);
            }
            for (id, result, at) in answers {
                self.alert.reply(id, result, at);
            }
            true
        }

        fn closed(&mut self) {
            WINDOW.store(0, Ordering::Release);
        }
    }

    /// `nlm-manager --preview-countdown [low|drop|lost] [shutdown|hibernate|sleep]
    /// [--lang zh|en|ja] [--dark|--light] [--seconds N] [--fail]`: the window with made-up
    /// data, for looking at it. No connection to the service is opened and the buttons send
    /// nothing: a click is printed, then answered as accepted (or, with `--fail`, as failed).
    /// The program ends two seconds after the countdown reaches zero. Debug builds only.
    #[cfg(debug_assertions)]
    pub fn preview(args: &[String]) {
        use crate::text::Lang;
        use nlm_core::ups::{Countdown, CountdownReason, StopAction, UpsLink, UpsValues};
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, SetTimer, TranslateMessage, MSG, WM_TIMER,
        };
        let has = |a: &str| args.iter().any(|x| x == a);
        let after = |a: &str| args.windows(2).find(|w| w[0] == a).map(|w| w[1].as_str());
        let lang = match after("--lang") {
            Some("en") => Lang::En,
            Some("ja") => Lang::Ja,
            _ => Lang::Zh,
        };
        let seconds: u64 = after("--seconds")
            .and_then(|s| s.parse().ok())
            .unwrap_or(60)
            .clamp(1, 3600);
        let action = if has("hibernate") {
            StopAction::Hibernate
        } else if has("sleep") {
            StopAction::Sleep
        } else {
            StopAction::Shutdown
        };
        let lost = has("lost");
        let st = UpsStatus {
            link: if lost || has("drop") {
                UpsLink::Failed("preview".into())
            } else {
                UpsLink::Connected
            },
            values: Some(UpsValues {
                status: "OB DISCHRG".into(),
                battery_charge: Some(if lost { 64.0 } else { 28.0 }),
                battery_runtime: Some(if lost { 1080.0 } else { 420.0 }),
                ..Default::default()
            }),
            updated_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs() as i64),
            countdown: Some(Countdown {
                action,
                remaining_secs: seconds,
                reason: if lost {
                    CountdownReason::LinkLost
                } else {
                    CountdownReason::LowBattery
                },
                remaining_ms: seconds * 1000,
            }),
            ..Default::default()
        };
        win::init_dpi_awareness();
        nlm_fluent::frame::set_cjk_ui(lang.cjk());
        let Some(mut alert) = Alert::new(lang, &st, Instant::now(), utc_offset()) else {
            return;
        };
        alert.shown_at(Instant::now());
        let preview = Preview {
            dark: if has("--dark") {
                Some(true)
            } else if has("--light") {
                Some(false)
            } else {
                None
            },
            fail: has("--fail"),
        };
        if win::open_alert(Box::new(Window {
            alert,
            preview: Some(preview),
        }))
        .is_none()
        {
            eprintln!("preview: the window could not be opened");
            return;
        }
        let end = Instant::now() + Duration::from_secs(seconds + 2);
        // SAFETY: a plain message loop on this thread; the thread timer only wakes it.
        unsafe {
            SetTimer(None, 0, 500, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_TIMER && msg.hwnd.0.is_null() && Instant::now() >= end {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::ups::{Countdown, UpsValues};
    use nlm_fluent::frame::{ApproxMeasure, Op, TextOp};
    use nlm_fluent::theme::Accent;

    const MS: ApproxMeasure = ApproxMeasure { dpi: 96 };
    /// 2023-11-14 22:13:20 UTC.
    const READ_AT: i64 = 1_700_000_000;

    fn status(reason: CountdownReason, action: StopAction, ms: u64) -> UpsStatus {
        UpsStatus {
            link: UpsLink::Connected,
            values: Some(UpsValues {
                status: "OB DISCHRG".into(),
                battery_charge: Some(28.0),
                battery_runtime: Some(420.0),
                ..Default::default()
            }),
            updated_at: Some(READ_AT),
            countdown: Some(Countdown {
                action,
                remaining_secs: ms.div_ceil(1000),
                reason,
                remaining_ms: ms,
            }),
            ..Default::default()
        }
    }

    fn alert(lang: Lang, reason: CountdownReason, action: StopAction, ms: u64, t0: Instant) -> Alert {
        let mut a = Alert::new(lang, &status(reason, action, ms), t0, 8 * 3600).expect("a countdown");
        // On the screen for a long time: presses count (see `presses_right_after_...`).
        a.shown = None;
        a
    }

    fn low(ms: u64, t0: Instant) -> Alert {
        alert(Lang::Zh, CountdownReason::LowBattery, StopAction::Shutdown, ms, t0)
    }

    fn theme(dark: bool) -> Theme {
        Theme::new(dark, Accent::default())
    }

    fn texts(f: &Frame) -> Vec<&TextOp> {
        f.ops
            .iter()
            .filter_map(|o| match o {
                Op::Text(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    fn has(f: &Frame, s: &str) -> bool {
        texts(f).iter().any(|t| t.text == s)
    }

    fn secs(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn centre(r: Rect) -> (i32, i32) {
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn seconds_have_three_decimals() {
        assert_eq!(seconds_text(secs(12_345)), "12.345");
        assert_eq!(seconds_text(secs(59_999)), "59.999");
        assert_eq!(seconds_text(secs(3_600_000)), "3600.000");
        assert_eq!(seconds_text(secs(7)), "0.007");
        assert_eq!(seconds_text(Duration::ZERO), "0.000");
    }

    /// The window counts by itself; the service's value moves it only when they differ by
    /// more than 250 ms.
    #[test]
    fn deadline_is_corrected_only_beyond_250_ms() {
        let t0 = Instant::now();
        let mut d = Deadline::default();
        assert!(d.sync(60_000, t0), "the first value is taken");
        let t1 = t0 + secs(1_000);
        assert_eq!(d.remaining(t1), secs(59_000));
        assert!(!d.sync(58_900, t1), "100 ms apart");
        assert!(!d.sync(59_250, t1), "exactly 250 ms apart");
        assert_eq!(d.remaining(t1), secs(59_000));
        assert!(d.sync(58_700, t1), "300 ms apart");
        assert_eq!(d.remaining(t1), secs(58_700));
        assert!(d.sync(59_400, t1), "the other way too");
        assert_eq!(d.remaining(t1), secs(59_400));
    }

    /// Never negative: at the end it stays at 0.000 until the service says what happened.
    #[test]
    fn remaining_stops_at_zero() {
        let t0 = Instant::now();
        let mut d = Deadline::default();
        d.sync(1_500, t0);
        assert_eq!(d.remaining(t0 + secs(1_500)), Duration::ZERO);
        assert_eq!(d.remaining(t0 + secs(90_000)), Duration::ZERO);
        assert_eq!(seconds_text(d.remaining(t0 + secs(90_000))), "0.000");
        assert_eq!(Deadline::default().remaining(t0), Duration::ZERO);
    }

    /// After the PC stalled or slept, the next value from the service puts the display right.
    #[test]
    fn a_stall_is_realigned_by_the_next_status() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let later = t0 + secs(600_000);
        assert_eq!(a.remaining(later), Duration::ZERO);
        assert!(a.status(
            &status(CountdownReason::LowBattery, StopAction::Shutdown, 45_000),
            later
        ));
        assert_eq!(a.remaining(later + secs(1_000)), secs(44_000));
    }

    /// A service from before `remaining_ms` existed sends 0 there: the whole seconds count.
    #[test]
    fn whole_seconds_when_milliseconds_are_missing() {
        let t0 = Instant::now();
        let mut st = status(CountdownReason::LowBattery, StopAction::Shutdown, 0);
        st.countdown.as_mut().unwrap().remaining_secs = 30;
        let a = Alert::new(Lang::Zh, &st, t0, 0).unwrap();
        assert_eq!(a.remaining(t0), secs(30_000));
    }

    /// No countdown, no window.
    #[test]
    fn nothing_to_show_without_a_countdown() {
        let mut st = status(CountdownReason::LowBattery, StopAction::Shutdown, 5_000);
        st.countdown = None;
        assert!(Alert::new(Lang::Zh, &st, Instant::now(), 0).is_none());
        let t0 = Instant::now();
        let mut a = low(5_000, t0);
        assert!(!a.status(&st, t0), "over: the window goes");
    }

    /// Bright red on every whole second, the theme's red half-way, a cosine in between, one
    /// cycle a second; the theme's red throughout when Windows' animations are off.
    #[test]
    fn seconds_colour_cycles_once_a_second() {
        for dark in [false, true] {
            let t = theme(dark);
            let hot = if dark { 0xFF3B3B } else { 0xFF1A1A };
            assert_eq!(seconds_color(&t, secs(5_000), true), hot);
            assert_eq!(seconds_color(&t, secs(4_000), true), hot);
            assert_eq!(seconds_color(&t, Duration::ZERO, true), hot);
            assert_eq!(seconds_color(&t, secs(5_500), true), t.status_err);
            let quarter = nlm_fluent::color::lerp(t.status_err, hot, 0.5);
            assert_eq!(seconds_color(&t, secs(5_250), true), quarter);
            assert_eq!(seconds_color(&t, secs(5_750), true), quarter);
            assert_eq!(
                seconds_color(&t, secs(5_100), true),
                seconds_color(&t, secs(4_100), true)
            );
            assert_ne!(
                seconds_color(&t, secs(5_100), true),
                seconds_color(&t, secs(5_300), true)
            );
            for ms in [5_000, 5_250, 5_500, 5_900] {
                assert_eq!(seconds_color(&t, secs(ms), false), t.status_err, "{ms}");
            }
        }
    }

    /// Only the seconds change colour.
    #[test]
    fn only_the_seconds_are_coloured() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let t = theme(false);
        let at = |a: &mut Alert, ms: u64, anim: bool| a.paint(96, &t, &MS, t0 + secs(ms), anim);
        let (whole, half) = (at(&mut a, 2_000, true), at(&mut a, 2_500, true));
        let digit = |f: &Frame| texts(f).iter().find(|x| x.font == Font::Display).unwrap().color;
        assert_eq!((digit(&whole), digit(&half)), (0xFF1A1A, t.status_err));
        assert_eq!(digit(&at(&mut a, 2_000, false)), t.status_err);
        let others = |f: &Frame| -> Vec<(String, u32)> {
            texts(f)
                .iter()
                .filter(|x| x.font != Font::Display)
                .map(|x| (x.text.clone(), x.color))
                .collect()
        };
        assert_eq!(others(&whole), others(&half));
        assert!(texts(&whole)
            .iter()
            .filter(|x| x.font == Font::Display)
            .all(|x| x.color == 0xFF1A1A));
    }

    /// Every character of the seconds has its own cell, all digits the same width, so a
    /// changing digit moves nothing, whatever the font; nor does a digit less.
    #[test]
    fn digits_stay_where_they_are() {
        let t0 = Instant::now();
        let a = low(12_345, t0);
        let l1 = a.layout(96, &MS, secs(12_345));
        let l2 = a.layout(96, &MS, secs(11_111));
        let l3 = a.layout(96, &MS, secs(9_999));
        let chars = |l: &Layout| l.cells.iter().map(|c| c.1).collect::<String>();
        assert_eq!(
            (chars(&l1), chars(&l2), chars(&l3)),
            ("12.345".into(), "11.111".into(), "9.999".into())
        );
        let xs = |l: &Layout| l.cells.iter().map(|c| (c.0.x, c.0.w)).collect::<Vec<_>>();
        assert_eq!(xs(&l1), xs(&l2));
        // One digit less: what is left stays in place.
        assert_eq!(xs(&l1)[1..], xs(&l3)[..]);
        assert_eq!((l1.unit, l1.w, l1.h), (l3.unit, l3.w, l3.h));
        // Digit cells are equally wide and at least as wide as the widest digit.
        let digit_w: Vec<i32> = l1.cells.iter().filter(|c| c.1 != '.').map(|c| c.0.w).collect();
        assert!(digit_w.windows(2).all(|w| w[0] == w[1]));
        let widest = ('0'..='9')
            .map(|c| MS.text_width(&c.to_string(), Font::Display))
            .max()
            .unwrap();
        assert!(digit_w[0] >= widest);
        // Cells follow one another without overlapping.
        assert!(l1.cells.windows(2).all(|w| w[0].0.right() <= w[1].0.x));
        // Drawn one character at a time, centred in its cell.
        let mut a = a;
        let f = a.paint(96, &theme(false), &MS, t0, true);
        let drawn: Vec<&TextOp> = texts(&f).into_iter().filter(|t| t.font == Font::Display).collect();
        assert_eq!(drawn.len(), 6);
        for (op, cell) in drawn.iter().zip(&l1.cells) {
            assert_eq!(
                (op.rect, op.text.clone(), op.align),
                (cell.0, cell.1.to_string(), Align::Center)
            );
        }
    }

    /// The seconds with their unit, and the two buttons, are centred; the buttons are equally
    /// wide, "cancel" (the primary one) on the left.
    #[test]
    fn seconds_and_buttons_are_centred() {
        let t0 = Instant::now();
        for (lang, action) in [
            (Lang::Zh, StopAction::Shutdown),
            (Lang::En, StopAction::Hibernate),
            (Lang::Ja, StopAction::Sleep),
        ] {
            let mut a = alert(lang, CountdownReason::LowBattery, action, 60_000, t0);
            let l = a.layout(96, &MS, secs(60_000));
            assert_eq!(l.w, 420);
            let (left, right) = (l.cells[0].0.x, l.w - l.unit.right());
            assert!((left - right).abs() <= 1, "{lang:?}: {left} {right}");
            assert_eq!(l.cancel.w, l.now.w, "{lang:?}");
            assert!(l.cancel.w >= 120 && l.cancel.h == 30 && l.now.h == 30);
            assert_eq!(l.now.x - l.cancel.right(), 8);
            assert!((l.cancel.x - (l.w - l.now.right())).abs() <= 1);
            assert_eq!(l.cancel.y, l.now.y);
            // The primary button is filled with the accent.
            let t = theme(false);
            let f = a.paint(96, &t, &MS, t0, true);
            let fill = |r: Rect| {
                f.ops.iter().find_map(|o| match o {
                    Op::RoundRect { rect, fill, .. } if *rect == r => Some(*fill),
                    _ => None,
                })
            };
            assert_eq!(fill(l.cancel), Some(t.accent.base));
            assert_eq!(fill(l.now), Some(t.btn_bg));
        }
    }

    /// Title, unit and button texts for the three actions and the two reasons.
    #[test]
    fn texts_follow_the_action_and_the_reason() {
        use CountdownReason::{LinkLost, LowBattery};
        use StopAction::{Hibernate, Shutdown, Sleep};
        let t0 = Instant::now();
        let cases = [
            (
                Lang::Zh,
                LowBattery,
                Shutdown,
                ["UPS 電量不足", "秒後關機", "取消關機", "立刻關機"],
            ),
            (
                Lang::Zh,
                LinkLost,
                Hibernate,
                ["停電期間失去 UPS 連線", "秒後休眠", "取消休眠", "立刻休眠"],
            ),
            (
                Lang::Zh,
                LowBattery,
                Sleep,
                ["UPS 電量不足", "秒後睡眠", "取消睡眠", "立刻睡眠"],
            ),
            (
                Lang::En,
                LowBattery,
                Shutdown,
                [
                    "UPS battery low",
                    "s until shutdown",
                    "Cancel shutdown",
                    "Shut down now",
                ],
            ),
            (
                Lang::En,
                LinkLost,
                Hibernate,
                [
                    "UPS connection lost during a power cut",
                    "s until hibernation",
                    "Cancel hibernation",
                    "Hibernate now",
                ],
            ),
            (
                Lang::En,
                LowBattery,
                Sleep,
                ["UPS battery low", "s until sleep", "Cancel sleep", "Sleep now"],
            ),
            (
                Lang::Ja,
                LowBattery,
                Shutdown,
                [
                    "UPS 残量低下",
                    "秒後にシャットダウン",
                    "シャットダウンを中止",
                    "今すぐシャットダウン",
                ],
            ),
            (
                Lang::Ja,
                LinkLost,
                Hibernate,
                [
                    "停電中に UPS との接続が失われました",
                    "秒後に休止状態",
                    "休止状態を中止",
                    "今すぐ休止状態",
                ],
            ),
            (
                Lang::Ja,
                LowBattery,
                Sleep,
                ["UPS 残量低下", "秒後にスリープ", "スリープを中止", "今すぐスリープ"],
            ),
        ];
        for (lang, reason, action, want) in cases {
            let mut a = alert(lang, reason, action, 60_000, t0);
            let f = a.paint(96, &theme(true), &MS, t0, true);
            for w in want {
                assert!(has(&f, w), "{lang:?} {reason:?} {action:?}: {w:?} missing");
            }
        }
    }

    /// The action changes during a countdown: the texts follow at once.
    #[test]
    fn a_new_action_changes_the_texts() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        a.status(
            &status(CountdownReason::LowBattery, StopAction::Sleep, 59_000),
            t0 + secs(1_000),
        );
        let f = a.paint(96, &theme(false), &MS, t0 + secs(1_000), true);
        assert!(has(&f, "取消睡眠") && has(&f, "立刻睡眠") && has(&f, "秒後睡眠"));
        assert!(!has(&f, "取消關機"));
    }

    /// In every language, at 100 % and 150 %, with the longest countdown and a failure shown,
    /// nothing leaves the window and no single line is cut.
    #[test]
    fn nothing_leaves_the_window() {
        let t0 = Instant::now();
        for dpi in [96u32, 144] {
            let ms = ApproxMeasure { dpi };
            for lang in [Lang::Zh, Lang::En, Lang::Ja] {
                for reason in [CountdownReason::LowBattery, CountdownReason::LinkLost] {
                    for action in [StopAction::Shutdown, StopAction::Hibernate, StopAction::Sleep] {
                        for fail in [false, true] {
                            let mut a = alert(lang, reason, action, 3_600_000, t0);
                            if fail {
                                fail_with(
                                    &mut a,
                                    Kind::Now,
                                    Failure::Other("the power API refused".into()),
                                    dpi,
                                    t0,
                                );
                            }
                            let (w, h) = a.size(dpi, &ms);
                            assert_eq!(w, nlm_fluent::metrics::scale(420, dpi));
                            let f = a.paint(dpi, &theme(false), &ms, t0, true);
                            let window = Rect::new(0, 0, w, h);
                            for t in texts(&f) {
                                let what = format!("{dpi} {lang:?} {reason:?} {action:?} {fail}: {:?}", t.text);
                                assert_eq!(t.rect.intersect(&window), Some(t.rect), "{what}");
                                if t.single_line {
                                    assert!(ms.text_width(&t.text, t.font) <= t.rect.w, "{what}");
                                } else {
                                    let lines = crate::ups::line_count(&ms, &t.text, t.font, t.rect.w);
                                    let (pt, ..) = t.font.spec();
                                    let line = (pt * dpi as f32 / 72.0 * 1.2) as i32;
                                    assert!(lines * line <= t.rect.h, "{what}: {lines} lines in {}", t.rect.h);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// 150 %: everything scales.
    #[test]
    fn scales_with_the_dpi() {
        let t0 = Instant::now();
        let a = low(60_000, t0);
        let (l1, l2) = (
            a.layout(96, &MS, secs(60_000)),
            a.layout(144, &ApproxMeasure { dpi: 144 }, secs(60_000)),
        );
        assert_eq!((l1.w, l2.w), (420, 630));
        assert_eq!((l1.cancel.h, l2.cancel.h), (30, 45));
        assert!((l2.h - l1.h * 3 / 2).abs() <= 4, "{} {}", l1.h, l2.h);
    }

    /// Why it counts, in the body.
    #[test]
    fn the_reason_is_explained() {
        let t0 = Instant::now();
        let t = theme(false);
        let mut a = low(60_000, t0);
        assert!(has(
            &a.paint(96, &t, &MS, t0, true),
            "市電中斷，電量或剩餘時間低於設定值。"
        ));
        // The connection drops while it counts: it goes on.
        let mut st = status(CountdownReason::LowBattery, StopAction::Shutdown, 59_000);
        st.link = UpsLink::Failed("timeout".into());
        a.status(&st, t0);
        assert!(has(&a.paint(96, &t, &MS, t0, true), "UPS 連線已中斷，倒數繼續進行。"));
        // A forced shutdown asked for by the NUT server.
        let mut st = status(CountdownReason::LowBattery, StopAction::Shutdown, 59_000);
        st.values.as_mut().unwrap().status = "OL FSD".into();
        a.status(&st, t0);
        assert!(has(&a.paint(96, &t, &MS, t0, true), "NUT 伺服器要求關機（FSD）。"));
        let mut a = alert(Lang::Zh, CountdownReason::LinkLost, StopAction::Shutdown, 60_000, t0);
        assert!(has(
            &a.paint(96, &t, &MS, t0, true),
            "已超過 60 秒無法讀取 UPS，最後狀態為電池供電。"
        ));
    }

    /// The UPS's last reading; with its time (local) once the UPS cannot be read.
    #[test]
    fn last_reading_line() {
        let t0 = Instant::now();
        let t = theme(false);
        let mut a = low(60_000, t0);
        assert!(has(&a.paint(96, &t, &MS, t0, true), "電量 28%，剩餘約 7 分鐘"));
        let mut st = status(CountdownReason::LinkLost, StopAction::Shutdown, 60_000);
        st.link = UpsLink::Failed("timeout".into());
        // 22:13:20 UTC is 06:13:20 at UTC+8.
        let mut a = Alert::new(Lang::Zh, &st, t0, 8 * 3600).unwrap();
        assert!(has(
            &a.paint(96, &t, &MS, t0, true),
            "最後讀數（06:13:20）：電量 28%，剩餘約 7 分鐘"
        ));
        let mut a = Alert::new(Lang::En, &st, t0, 0).unwrap();
        assert!(has(
            &a.paint(96, &t, &MS, t0, true),
            "Last reading (22:13:20): charge 28%, about 7 min left"
        ));
        let mut a = Alert::new(Lang::Ja, &st, t0, 9 * 3600).unwrap();
        assert!(has(
            &a.paint(96, &t, &MS, t0, true),
            "最後の読み取り（07:13:20）：充電 28%、残り約 7 分"
        ));
        // Under a minute: seconds. Only what the UPS reported is shown.
        st.values.as_mut().unwrap().battery_runtime = Some(40.0);
        let mut a = Alert::new(Lang::Zh, &st, t0, 8 * 3600).unwrap();
        assert!(has(
            &a.paint(96, &t, &MS, t0, true),
            "最後讀數（06:13:20）：電量 28%，剩餘約 40 秒"
        ));
        st.values.as_mut().unwrap().battery_runtime = None;
        let mut a = Alert::new(Lang::Zh, &st, t0, 8 * 3600).unwrap();
        assert!(has(&a.paint(96, &t, &MS, t0, true), "最後讀數（06:13:20）：電量 28%"));
        // Never read: no line, and the window is that much lower.
        let with = a.size(96, &MS).1;
        st.values = None;
        let mut a = Alert::new(Lang::Zh, &st, t0, 8 * 3600).unwrap();
        let f = a.paint(96, &t, &MS, t0, true);
        assert!(!texts(&f).iter().any(|x| x.text.contains("讀數")));
        assert!(a.size(96, &MS).1 < with);
    }

    /// Clicks the button of `kind` and lets the command fail.
    fn fail_with(a: &mut Alert, kind: Kind, failure: Failure, dpi: u32, now: Instant) {
        let ms = ApproxMeasure { dpi };
        let l = a.layout(dpi, &ms, Duration::ZERO);
        let (x, y) = centre(if kind == Kind::Cancel { l.cancel } else { l.now });
        a.mouse_down(x, y, dpi, &ms, now);
        a.mouse_up(x, y, dpi, &ms, now);
        let sent = a.take_commands();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].kind, kind);
        a.reply(sent[0].id, Err(failure), now);
        assert!(a.layout(dpi, &ms, Duration::ZERO).fail.is_some());
    }

    /// The buttons' commands since the last call, without their numbers.
    fn sent(a: &mut Alert) -> Vec<Kind> {
        a.take_commands().iter().map(|c| c.kind).collect()
    }

    fn click(a: &mut Alert, r: Rect, now: Instant) {
        let (x, y) = centre(r);
        a.mouse_move(x, y, 96, &MS);
        a.mouse_down(x, y, 96, &MS, now);
        a.mouse_up(x, y, 96, &MS, now);
    }

    /// Pressed at `down`, released at `up`, both in the middle of `r`.
    fn press(a: &mut Alert, r: Rect, down: Instant, up: Instant) {
        let (x, y) = centre(r);
        a.mouse_move(x, y, 96, &MS);
        a.mouse_down(x, y, 96, &MS, down);
        a.mouse_up(x, y, 96, &MS, up);
    }

    /// The window appears in the middle of the screen without being asked for: a click
    /// meant for what was there before must not cancel or shut down. For half a second
    /// after it is shown, presses on the buttons do nothing.
    #[test]
    fn presses_right_after_the_window_appears_do_nothing() {
        let t0 = Instant::now();
        let st = |ms| status(CountdownReason::LowBattery, StopAction::Shutdown, ms);
        let mut a = Alert::new(Lang::Zh, &st(60_000), t0, 0).unwrap();
        // Shown later than the status arrived: the time on the screen is what counts.
        let t0 = t0 + secs(300);
        a.shown_at(t0);
        let l = a.layout(96, &MS, secs(60_000));
        for r in [l.cancel, l.now] {
            press(&mut a, r, t0, t0);
            press(&mut a, r, t0 + secs(490), t0 + secs(490));
            assert!(a.take_commands().is_empty(), "0.49 s");
            // Pressed in time, released after it: nothing either.
            press(&mut a, r, t0 + secs(499), t0 + secs(2_000));
            assert!(a.take_commands().is_empty(), "pressed too early");
        }
        // The buttons look as always, and the window can be moved.
        assert!(!disabled(&mut a, t0 + secs(100)));
        let (x, y) = centre(l.now);
        assert!(!a.mouse_down(x, y, 96, &MS, t0 + secs(100)), "nothing is pressed");
        let f = a.paint(96, &theme(false), &MS, t0 + secs(100), true);
        let (mask, alpha) = theme(false).pressed_overlay();
        assert!(!f.ops.iter().any(|o| matches!(o,
            Op::RoundRect { fill, alpha: al, .. } if *fill == mask && *al == alpha)));
        a.mouse_up(x, y, 96, &MS, t0 + secs(100));
        assert!(a.drag_region(10, 10, 96, &MS));
        // A status for the same window does not start the half second again.
        assert!(a.status(&st(59_600), t0 + secs(400)));
        assert!(a.follow(0, &st(59_550), t0 + secs(450)));
        press(&mut a, l.now, t0 + secs(500), t0 + secs(500));
        assert_eq!(sent(&mut a), [Kind::Now], "0.5 s");
        // Neither does another countdown in the window that is already there.
        let t1 = t0 + secs(10_000);
        assert!(a.follow(1, &st(30_000), t1));
        press(&mut a, l.cancel, t1, t1);
        assert_eq!(sent(&mut a), [Kind::Cancel]);

        // A window opened again counts again.
        let t2 = t0 + secs(20_000);
        let mut b = Alert::new(Lang::Zh, &st(40_000), t2, 0).unwrap();
        b.shown_at(t2);
        press(&mut b, l.cancel, t2 + secs(490), t2 + secs(490));
        assert!(b.take_commands().is_empty());
        press(&mut b, l.cancel, t2 + secs(500), t2 + secs(500));
        assert_eq!(sent(&mut b), [Kind::Cancel]);
        // Not told when it was shown: from the status it was made for.
        let mut c = Alert::new(Lang::Zh, &st(40_000), t2, 0).unwrap();
        press(&mut c, l.now, t2 + secs(490), t2 + secs(490));
        assert!(c.take_commands().is_empty());
        press(&mut c, l.now, t2 + secs(500), t2 + secs(500));
        assert_eq!(sent(&mut c), [Kind::Now]);
    }

    /// A button acts when the pointer is released on it, not when it is pressed, and not
    /// when the pointer left it first.
    #[test]
    fn buttons_act_on_release() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let l = a.layout(96, &MS, secs(60_000));
        let (x, y) = centre(l.now);
        a.mouse_down(x, y, 96, &MS, t0);
        assert!(a.take_commands().is_empty(), "pressed only");
        // The press mask is on the button, as on every other control.
        let t = theme(false);
        let f = a.paint(96, &t, &MS, t0, true);
        let (mask, alpha) = t.pressed_overlay();
        assert!(f.ops.iter().any(|o| matches!(o,
            Op::RoundRect { rect, fill, alpha: al, .. } if *rect == l.now && *fill == mask && *al == alpha)));
        let (cx, cy) = centre(l.cancel);
        a.mouse_up(cx, cy, 96, &MS, t0);
        assert!(a.take_commands().is_empty(), "released on the other button");
        a.mouse_down(x, y, 96, &MS, t0);
        a.mouse_up(5, 5, 96, &MS, t0);
        assert!(a.take_commands().is_empty(), "released outside");
        // "Now" runs at the first click: no second question.
        click(&mut a, l.now, t0);
        assert_eq!(sent(&mut a), [Kind::Now]);
        let mut a = low(60_000, t0);
        click(&mut a, l.cancel, t0);
        assert_eq!(sent(&mut a), [Kind::Cancel]);
    }

    fn disabled(a: &mut Alert, now: Instant) -> bool {
        let t = theme(false);
        let l = a.layout(96, &MS, a.remaining(now));
        let f = a.paint(96, &t, &MS, now, true);
        let label_color = |r: Rect| {
            texts(&f)
                .iter()
                .find(|x| x.rect == r && x.font == Font::Body)
                .map(|x| x.color)
                .unwrap()
        };
        let (c, n) = (label_color(l.cancel), label_color(l.now));
        assert_eq!(c == t.text_disabled, n == t.text_disabled, "both or neither");
        c == t.text_disabled
    }

    /// Once sent, both buttons are off until the answer; a failure brings them back and says
    /// why, without changing the window's width or moving the buttons' row sideways.
    #[test]
    fn a_failure_keeps_the_window_and_says_why() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let l = a.layout(96, &MS, secs(60_000));
        assert!(!disabled(&mut a, t0) && l.fail.is_none());
        click(&mut a, l.cancel, t0);
        let cmd = a.take_commands();
        assert_eq!(cmd.iter().map(|c| c.kind).collect::<Vec<_>>(), [Kind::Cancel]);
        assert!(disabled(&mut a, t0));
        click(&mut a, l.now, t0);
        click(&mut a, l.cancel, t0);
        assert!(a.take_commands().is_empty(), "nothing more while waiting");

        a.reply(cmd[0].id, Err(Failure::Unreachable), t0 + secs(200));
        assert!(!disabled(&mut a, t0 + secs(200)));
        let l2 = a.layout(96, &MS, secs(59_800));
        let fail = l2.fail.expect("room for the reason");
        assert_eq!((l2.w, l2.cancel.x, l2.cancel.w), (l.w, l.cancel.x, l.cancel.w));
        assert_eq!(
            l2.h - l.h,
            l2.cancel.y - l.cancel.y,
            "the window grows by the reason's room"
        );
        assert!(fail.bottom() <= l2.cancel.y && fail.y > l2.cells[0].0.bottom());
        let t = theme(false);
        let f = a.paint(96, &t, &MS, t0 + secs(200), true);
        let line = texts(&f)
            .into_iter()
            .find(|x| x.text.starts_with("取消關機失敗："))
            .expect("the reason");
        assert_eq!(line.text, "取消關機失敗：無法連線到 NasLanManager 服務。倒數仍在進行。");
        assert_eq!(line.color, t.status_warn);
        // The countdown goes on.
        assert_eq!(a.remaining(t0 + secs(1_000)), secs(59_000));
        // The next try clears the old reason.
        click(&mut a, l2.now, t0 + secs(300));
        assert_eq!(sent(&mut a), [Kind::Now]);
        assert!(a.layout(96, &MS, secs(59_000)).fail.is_none());
    }

    #[test]
    fn failure_texts() {
        let t0 = Instant::now();
        let cases = [
            (
                Lang::Zh,
                Kind::Now,
                Failure::NoReply,
                "立刻關機失敗：服務沒有回應。倒數仍在進行。",
            ),
            (
                Lang::Zh,
                Kind::Cancel,
                Failure::TooLate,
                "取消關機失敗：動作已開始執行，無法取消。",
            ),
            (Lang::Zh, Kind::Now, Failure::Over, "立刻關機失敗：倒數已結束或已取消。"),
            (
                Lang::Zh,
                Kind::Now,
                Failure::Other("access denied".into()),
                "立刻關機失敗：access denied。",
            ),
            (
                Lang::Zh,
                Kind::Now,
                Failure::NotStarted,
                "立刻關機失敗：動作未能開始，倒數繼續。",
            ),
            (Lang::Zh, Kind::Now, Failure::Stopping, "立刻關機失敗：服務正在停止。"),
            (
                Lang::Zh,
                Kind::Cancel,
                Failure::Stopping,
                "取消關機失敗：服務正在停止。",
            ),
            (Lang::Zh, Kind::Now, Failure::Running, "立刻關機失敗：動作已在執行中。"),
            // Worded for the button that was pressed, whatever the service called it.
            (Lang::Zh, Kind::Now, Failure::TooLate, "立刻關機失敗：動作已在執行中。"),
            (
                Lang::Zh,
                Kind::Cancel,
                Failure::Running,
                "取消關機失敗：動作已開始執行，無法取消。",
            ),
            (
                Lang::En,
                Kind::Now,
                Failure::NotStarted,
                "Shut down now failed: the action could not be started; the countdown goes on.",
            ),
            (
                Lang::En,
                Kind::Now,
                Failure::Stopping,
                "Shut down now failed: the service is stopping.",
            ),
            (
                Lang::En,
                Kind::Now,
                Failure::Running,
                "Shut down now failed: the action is already running.",
            ),
            (
                Lang::Ja,
                Kind::Now,
                Failure::NotStarted,
                "今すぐシャットダウンを実行できませんでした：動作を開始できませんでした。カウントダウンは続行します。",
            ),
            (
                Lang::Ja,
                Kind::Now,
                Failure::Stopping,
                "今すぐシャットダウンを実行できませんでした：サービスを停止しています。",
            ),
            (
                Lang::Ja,
                Kind::Now,
                Failure::Running,
                "今すぐシャットダウンを実行できませんでした：動作はすでに実行中です。",
            ),
            (
                Lang::Ja,
                Kind::Now,
                Failure::Other("access denied".into()),
                "今すぐシャットダウンを実行できませんでした：access denied。",
            ),
            (
                Lang::En,
                Kind::Cancel,
                Failure::Unreachable,
                "Cancel shutdown failed: the NasLanManager service cannot be reached. The countdown goes on.",
            ),
            (
                Lang::En,
                Kind::Now,
                Failure::Other("access denied".into()),
                "Shut down now failed: access denied.",
            ),
            (
                Lang::Ja,
                Kind::Cancel,
                Failure::TooLate,
                "シャットダウンを中止できませんでした：動作はすでに開始されており、中止できません。",
            ),
        ];
        for (lang, kind, failure, want) in cases {
            let mut a = alert(lang, CountdownReason::LowBattery, StopAction::Shutdown, 60_000, t0);
            fail_with(&mut a, kind, failure, 96, t0);
            let f = a.paint(96, &theme(false), &MS, t0, true);
            assert!(
                has(&f, want),
                "{want:?} not in {:?}",
                texts(&f).iter().map(|t| &t.text).collect::<Vec<_>>()
            );
        }
    }

    /// What the service answers, as a reason. The service has no constants for these
    /// messages; each is copied from the line named beside it (as of T-003) and has to be
    /// kept in step by hand.
    #[test]
    fn service_answers_become_reasons() {
        let cases = [
            // nlm-service/src/ups.rs:835, `cancel_shutdown`, `Cancel::Running`.
            ("too late: the action is already running", Failure::TooLate),
            // nlm-service/src/ups.rs:840, `cancel_shutdown`, `Cancel::AlreadyRan`.
            ("too late: the action already ran", Failure::TooLate),
            // C1: the countdown ended or was cancelled before the button was pressed.
            // nlm-service/src/ups.rs:874, `shutdown_now`, `Refused::NoCountdown`, and
            // nlm-service/src/app.rs:992, `Request::ShutdownNow` without UPS monitoring.
            ("no shutdown countdown is running", Failure::Over),
            // nlm-service/src/ups.rs:875, `shutdown_now`, `Refused::AlreadyRunning`.
            ("the action is already running", Failure::Running),
            // nlm-service/src/ups.rs:880 and 903, `shutdown_now`: the result never came.
            ("the service is stopping", Failure::Stopping),
            // nlm-service/src/ups.rs:890, `shutdown_now`, `Withdrawn::Resumed`.
            (
                "the action could not be started; the countdown goes on",
                Failure::NotStarted,
            ),
            // nlm-service/src/ups.rs:893, `shutdown_now`, `Withdrawn::Over`.
            (
                "the action was not started; the countdown is over (the power is back, or the settings changed)",
                Failure::Over,
            ),
        ];
        for (message, want) in cases {
            assert_eq!(Failure::from_service(message), want, "{message}");
        }
        // Anything else is shown as it came.
        assert_eq!(
            Failure::from_service("shutdown failed: access denied"),
            Failure::Other("shutdown failed: access denied".into())
        );
        // Text from outside: one line, no control characters, a bounded length.
        let Failure::Other(s) = Failure::from_service(&format!("a\r\nb\u{7}{}", "x".repeat(1000))) else {
            panic!("other");
        };
        assert!(s.starts_with("a b") && !s.chars().any(char::is_control));
        assert_eq!(s.chars().count(), REASON_MAX, "cut to the limit, the ellipsis included");
        assert!(s.ends_with('…'));
        // S10: spaces count too, and none is left before the ellipsis.
        for message in [
            "y ".repeat(500),
            format!("{} {}", "x".repeat(REASON_MAX - 1), "tail"),
            format!("{}  \t {}", "x".repeat(REASON_MAX), "tail"),
            " z".repeat(REASON_MAX),
        ] {
            let Failure::Other(s) = Failure::from_service(&message) else {
                panic!("other");
            };
            assert!(s.chars().count() <= REASON_MAX, "{} chars", s.chars().count());
            assert!(s.ends_with('…') && !s.ends_with(" …") && !s.contains("  "), "{s:?}");
        }
        let exactly = "x".repeat(REASON_MAX);
        assert_eq!(Failure::from_service(&exactly), Failure::Other(exactly.clone()), "fits");
        // S10: nothing that reorders or hides text (the rules of the notification center).
        assert_eq!(
            Failure::from_service("access\u{202E}deined \u{200B}\u{2066}now\u{2069}\u{FEFF}"),
            Failure::Other("accessdeined now".into())
        );
        // S10: nothing to show.
        for message in ["", "  \r\n", "\u{202E}\u{200B}", "。", " . "] {
            assert_eq!(
                Failure::from_service(message),
                Failure::Other(String::new()),
                "{message:?}"
            );
        }
    }

    /// S10: a refusal without words is a failure without a reason, not "failed: .".
    #[test]
    fn a_failure_without_a_reason() {
        let t0 = Instant::now();
        for (lang, kind, want) in [
            (Lang::Zh, Kind::Now, "立刻關機失敗。"),
            (Lang::Zh, Kind::Cancel, "取消關機失敗。"),
            (Lang::En, Kind::Now, "Shut down now failed."),
            (Lang::Ja, Kind::Now, "今すぐシャットダウンを実行できませんでした。"),
            (Lang::Ja, Kind::Cancel, "シャットダウンを中止できませんでした。"),
        ] {
            let mut a = alert(lang, CountdownReason::LowBattery, StopAction::Shutdown, 60_000, t0);
            fail_with(&mut a, kind, Failure::from_service(" \u{200B}"), 96, t0);
            let f = a.paint(96, &theme(false), &MS, t0, true);
            assert!(
                has(&f, want),
                "{want:?} not in {:?}",
                texts(&f).iter().map(|t| &t.text).collect::<Vec<_>>()
            );
        }
    }

    /// S8: the system took the pointer away while a button was held (no release arrives).
    /// A later release on that button, with no press of its own, sends nothing.
    #[test]
    fn a_release_without_its_press_does_nothing() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let l = a.layout(96, &MS, secs(60_000));
        for r in [l.now, l.cancel] {
            let (x, y) = centre(r);
            a.mouse_move(x, y, 96, &MS);
            assert!(a.mouse_down(x, y, 96, &MS, t0));
            assert!(a.capture_lost(), "the press mask goes: repaint");
            assert!(a.pressed.is_none());
            assert!(!a.capture_lost(), "nothing was held");
            a.mouse_up(x, y, 96, &MS, t0);
            assert!(a.take_commands().is_empty(), "capture lost");

            assert!(a.mouse_down(x, y, 96, &MS, t0));
            a.mouse_leave();
            assert!(a.pressed.is_none());
            a.mouse_move(x, y, 96, &MS);
            a.mouse_up(x, y, 96, &MS, t0);
            assert!(a.take_commands().is_empty(), "the pointer left");

            // Never pressed at all.
            a.mouse_up(x, y, 96, &MS, t0);
            assert!(a.take_commands().is_empty());
        }
        // A press of its own still works afterwards.
        click(&mut a, l.cancel, t0);
        assert_eq!(sent(&mut a), [Kind::Cancel]);
    }

    /// S13: the link thread is stuck: no status and no answer arrive. Only time passes and
    /// the window is painted; after 20 s the buttons work again and the window says that
    /// the service did not answer. Frames keep coming for that, also at 0.000.
    #[test]
    fn a_command_is_given_up_without_any_status() {
        let t0 = Instant::now();
        let mut a = low(8_000, t0);
        let l = a.layout(96, &MS, secs(8_000));
        let before = a.size(96, &MS);
        click(&mut a, l.cancel, t0);
        assert_eq!(sent(&mut a), [Kind::Cancel]);
        let t = theme(false);
        let last = t0 + PENDING_MAX - secs(1);
        let f = a.paint(96, &t, &MS, last, true);
        assert!(!has(&f, "取消關機失敗：服務沒有回應。倒數仍在進行。"));
        assert!(a.pending.is_some());
        assert!(a.remaining(last).is_zero());
        assert!(a.animating(last), "frames while an answer is waited for");
        let late = t0 + PENDING_MAX;
        let f = a.paint(96, &t, &MS, late, true);
        assert!(has(&f, "取消關機失敗：服務沒有回應。倒數仍在進行。"));
        assert!(a.pending.is_none());
        assert!(!disabled(&mut a, late));
        assert!(a.size(96, &MS).1 > before.1, "room for the reason");
        assert!(!a.animating(late + secs(1_000)), "nothing left to wait for");
    }

    /// S9: an answer that never comes (the link's own 15 s limit failed too) does not keep
    /// the buttons off for ever.
    #[test]
    fn a_command_is_not_waited_for_for_ever() {
        let t0 = Instant::now();
        let st = |ms| status(CountdownReason::LowBattery, StopAction::Shutdown, ms);
        let mut a = low(600_000, t0);
        let l = a.layout(96, &MS, secs(600_000));
        let sent_at = t0 + secs(1_000);
        click(&mut a, l.now, sent_at);
        let old = a.take_commands()[0];
        assert!(PENDING_MAX > Duration::from_secs(15), "longer than the link waits");
        assert!(a.status(&st(580_000), sent_at + PENDING_MAX - secs(1)));
        assert!(disabled(&mut a, sent_at + PENDING_MAX - secs(1)), "still waiting");
        assert!(a.status(&st(579_000), sent_at + PENDING_MAX));
        assert!(!disabled(&mut a, sent_at + PENDING_MAX));
        assert_eq!(a.failure, Some((Kind::Now, Failure::NoReply)));
        // Its answer, should it come after all, is not wanted any more.
        a.reply(old.id, Ok(()), sent_at + PENDING_MAX);
        assert!(!disabled(&mut a, sent_at + PENDING_MAX));
        assert_eq!(a.failure, Some((Kind::Now, Failure::NoReply)));
    }

    /// Accepted by the service: the buttons stay off while the window waits for the status
    /// that closes it. Should the countdown still be there seconds later, they come back.
    #[test]
    fn an_accepted_command_keeps_the_buttons_off() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let l = a.layout(96, &MS, secs(60_000));
        click(&mut a, l.cancel, t0);
        let cmd = a.take_commands();
        a.reply(cmd[0].id, Ok(()), t0 + secs(100));
        assert!(disabled(&mut a, t0 + secs(100)));
        // A status made before the answer may still arrive.
        let st = |ms| status(CountdownReason::LowBattery, StopAction::Shutdown, ms);
        assert!(a.status(&st(59_000), t0 + secs(1_000)));
        assert!(disabled(&mut a, t0 + secs(1_000)));
        assert!(a.status(&st(56_000), t0 + secs(4_000)));
        assert!(
            !disabled(&mut a, t0 + secs(4_000)),
            "still counting: the buttons work again"
        );
    }

    /// An answer nobody waits for (an older click, another window) changes nothing.
    #[test]
    fn a_stray_answer_is_ignored() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        a.reply(7, Ok(()), t0);
        assert!(!disabled(&mut a, t0));
    }

    /// S1: the answer to an earlier command (its 15 s ran out, the button was pressed
    /// again) is not taken for the answer to the newer one.
    #[test]
    fn a_late_answer_to_an_earlier_command_is_ignored() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let l = a.layout(96, &MS, secs(60_000));
        click(&mut a, l.cancel, t0);
        let first = a.take_commands()[0];
        a.reply(first.id, Err(Failure::NoReply), t0);
        // The reason takes a line: the buttons moved.
        let l = a.layout(96, &MS, secs(60_000));
        click(&mut a, l.cancel, t0);
        let second = a.take_commands()[0];
        assert_eq!((first.kind, second.kind), (Kind::Cancel, Kind::Cancel));
        assert_ne!(first.id, second.id);
        // The first one answers after all.
        a.reply(first.id, Ok(()), t0);
        assert!(
            a.pending.is_some() && a.accepted.is_none(),
            "still waiting for the second"
        );
        a.reply(second.id, Err(Failure::Unreachable), t0);
        assert!(a.pending.is_none());
        assert_eq!(a.failure, Some((Kind::Cancel, Failure::Unreachable)));
        // Numbers are not shared between windows either.
        let mut b = low(60_000, t0);
        let l = b.layout(96, &MS, secs(60_000));
        click(&mut b, l.cancel, t0);
        let other = b.take_commands()[0];
        assert!(other.id != first.id && other.id != second.id);
    }

    /// S1: a countdown ended and another began before the window was told (the two statuses
    /// were merged). Nothing of the first one is left: its full length, its digits, the
    /// command it waits for, its failure.
    #[test]
    fn another_countdown_starts_afresh() {
        let t0 = Instant::now();
        let st = |ms| status(CountdownReason::LowBattery, StopAction::Shutdown, ms);
        let mut a = low(600_000, t0).with_run(1);
        fail_with(&mut a, Kind::Now, Failure::NoReply, 96, t0);
        let l = a.layout(96, &MS, secs(600_000));
        click(&mut a, l.cancel, t0);
        let old = a.take_commands()[0];
        assert!(disabled(&mut a, t0));
        // The same countdown goes on: nothing is reset.
        assert!(a.follow(1, &st(599_000), t0 + secs(1_000)));
        assert!(disabled(&mut a, t0 + secs(1_000)));
        assert_eq!((a.total, a.digits), (secs(600_000), 3));

        let t1 = t0 + secs(5_000);
        assert!(a.follow(2, &st(30_000), t1));
        assert_eq!(a.remaining(t1), secs(30_000));
        assert_eq!((a.total, a.digits), (secs(30_000), 2), "the bar is full again");
        assert!(!disabled(&mut a, t1), "the buttons work");
        assert!(a.layout(96, &MS, secs(30_000)).fail.is_none());
        assert!(a.take_commands().is_empty());
        // The answer to the first countdown's command changes nothing.
        a.reply(old.id, Ok(()), t1);
        assert!(!disabled(&mut a, t1));
        assert!(!a.follow(2, &idle(), t1), "over");
    }

    /// S6: the time of day of a reading, for any number the service may send.
    #[test]
    fn clock_of_a_reading() {
        assert_eq!(clock(13 * 3600 + 5, 8 * 3600), "21:00:05");
        assert_eq!(clock(1_800_000_000, 0), "08:00:00");
        assert_eq!(clock(3600, -5 * 3600), "20:00:00", "the day before");
        assert_eq!(clock(23 * 3600 + 59 * 60 + 59, 1), "00:00:00");
        for at in [i64::MAX, i64::MIN, 0, -1] {
            for offset in [i64::MAX, i64::MIN, 0, 50_400, -43_200] {
                let c = clock(at, offset);
                assert_eq!(c.len(), 8, "{at} {offset}: {c}");
                assert!(c.as_str() < "24:00:00", "{c}");
            }
        }
        assert_eq!(clock(i64::MAX, i64::MAX), "07:00:14");
    }

    /// Anywhere but the buttons moves the window.
    #[test]
    fn the_window_is_dragged_by_its_body() {
        let t0 = Instant::now();
        let a = low(60_000, t0);
        let l = a.layout(96, &MS, secs(60_000));
        for r in [l.cancel, l.now] {
            let (x, y) = centre(r);
            assert!(!a.drag_region(x, y, 96, &MS));
            assert!(!a.drag_region(r.x, r.y, 96, &MS) && !a.drag_region(r.right() - 1, r.bottom() - 1, 96, &MS));
        }
        assert!(a.drag_region(10, 10, 96, &MS));
        assert!(
            a.drag_region(l.cancel.x - 1, l.cancel.y, 96, &MS),
            "the footer beside the buttons"
        );
        let (x, y) = centre(l.cells[0].0);
        assert!(a.drag_region(x, y, 96, &MS));
    }

    /// The bar shrinks with the time left, from the longest time seen.
    #[test]
    fn progress_bar_follows_the_time_left() {
        let t0 = Instant::now();
        let mut a = low(60_000, t0);
        let t = theme(false);
        let bar = |a: &mut Alert, at: Instant| {
            let f = a.paint(96, &t, &MS, at, true);
            let v: Vec<i32> = f
                .ops
                .iter()
                .filter_map(|o| match o {
                    Op::RoundRect { rect, fill, .. } if rect.h == 4 && *fill == t.status_err => Some(rect.w),
                    _ => None,
                })
                .collect();
            v.first().copied().unwrap_or(0)
        };
        let full = bar(&mut a, t0);
        assert_eq!(full, 420 - 2 * 24);
        assert!((bar(&mut a, t0 + secs(30_000)) - full / 2).abs() <= 1);
        assert_eq!(bar(&mut a, t0 + secs(60_000)), 0);
    }

    /// Frames are wanted while it counts; at 0.000 nothing moves any more.
    #[test]
    fn animates_while_counting() {
        let t0 = Instant::now();
        let a = low(2_000, t0);
        assert!(a.animating(t0) && a.animating(t0 + secs(1_999)));
        assert!(!a.animating(t0 + secs(2_500)));
    }

    fn idle() -> UpsStatus {
        UpsStatus {
            countdown: None,
            ..status(CountdownReason::LowBattery, StopAction::Shutdown, 0)
        }
    }

    /// The window opens when a countdown is reported, once; further statuses only update it;
    /// it closes when the countdown is gone. Without a countdown the UI thread is not even
    /// told (the tray alone costs nothing).
    #[test]
    fn opens_once_and_closes_with_the_countdown() {
        let t0 = Instant::now();
        let counting = |ms| status(CountdownReason::LowBattery, StopAction::Shutdown, ms);
        let mut f = Feed::new();
        assert_eq!(f.step(false), Step::Nothing);
        assert!(!f.publish(Some(&idle()), t0), "nothing to do");
        assert!(!f.publish(Some(&idle()), t0));
        assert_eq!(f.step(false), Step::Nothing);

        assert!(f.publish(Some(&counting(60_000)), t0));
        assert_eq!(f.step(false), Step::Open);
        assert!(f.publish(Some(&counting(59_000)), t0 + secs(1_000)));
        assert_eq!(
            f.step(true),
            Step::Update,
            "the same window: not opened again, not moved"
        );
        let (st, at, run) = f.counting().expect("the newest status");
        assert_eq!((st.countdown.unwrap().remaining_ms, at), (59_000, t0 + secs(1_000)));

        // Cancelled, power back, or the action ran.
        assert!(f.publish(Some(&idle()), t0 + secs(2_000)));
        assert_eq!(f.step(true), Step::Close);
        assert!(f.counting().is_none());
        assert!(!f.publish(Some(&idle()), t0 + secs(3_000)), "told once");
        assert_eq!(f.step(false), Step::Nothing);

        // S1: another countdown has another number, also when the window was never told
        // that the first one ended (ended and begun between two looks of the UI thread).
        assert!(f.publish(Some(&counting(20_000)), t0 + secs(4_000)));
        let (_, _, next) = f.counting().unwrap();
        assert_ne!(next, run);
        assert!(f.publish(Some(&counting(19_000)), t0 + secs(5_000)));
        assert_eq!(f.counting().unwrap().2, next, "the same countdown");
        assert_eq!(f.step(true), Step::Update);
        assert!(f.publish(None, t0 + secs(6_000)));
        assert!(f.publish(Some(&counting(18_000)), t0 + secs(7_000)));
        assert_ne!(f.counting().unwrap().2, next, "after the connection came back");
    }

    /// The connection to the service is lost: the window closes. Back, and still counting:
    /// it is shown again. The same after the manager starts during a countdown.
    #[test]
    fn closes_without_the_service_and_returns_with_it() {
        let t0 = Instant::now();
        let counting = status(CountdownReason::LinkLost, StopAction::Sleep, 40_000);
        let mut f = Feed::new();
        assert!(f.publish(Some(&counting), t0));
        assert_eq!(f.step(false), Step::Open);
        assert!(f.publish(None, t0 + secs(1_000)));
        assert_eq!(f.step(true), Step::Close);
        assert!(!f.publish(None, t0 + secs(6_000)), "still down: nothing new");
        assert!(f.publish(Some(&counting), t0 + secs(11_000)));
        assert_eq!(f.step(false), Step::Open);
    }

    /// Answers wait for the window to fetch them; those of a countdown that is over are
    /// dropped, so they never reach the next window.
    #[test]
    fn answers_are_kept_for_the_window_only_while_counting() {
        let t0 = Instant::now();
        let mut f = Feed::new();
        f.publish(
            Some(&status(CountdownReason::LowBattery, StopAction::Shutdown, 9_000)),
            t0,
        );
        f.reply(4, Err(Failure::NoReply), t0);
        assert_eq!(f.take_replies(), [(4, Err(Failure::NoReply), t0)]);
        assert!(f.take_replies().is_empty());
        f.reply(5, Ok(()), t0);
        f.publish(Some(&idle()), t0);
        assert!(f.take_replies().is_empty());
        f.reply(5, Ok(()), t0);
        assert!(f.take_replies().is_empty(), "no window to tell");
    }

    /// What the window keeps of a status has no event list (up to 200 entries a second).
    #[test]
    fn the_event_list_is_not_copied() {
        let mut st = status(CountdownReason::LowBattery, StopAction::Shutdown, 9_000);
        st.events = vec![Default::default(); 50];
        let mut f = Feed::new();
        f.publish(Some(&st), Instant::now());
        assert!(f.counting().unwrap().0.events.is_empty());
    }
}
