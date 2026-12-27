//! Glue between the platform-neutral [`ControlCenter`] and the Win32 host.

use crate::link::{self, Command};
use crate::text::Lang;
use crate::ui::{ControlCenter, Cx, ServiceView};
use nlm_fluent::frame::Frame;
use nlm_fluent::win::{self, App, EventCx, PaintCx};
use std::sync::atomic::{AtomicIsize, Ordering};

use std::time::Instant;
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

static WINDOW: AtomicIsize = AtomicIsize::new(0);

fn view() -> ServiceView {
    let s = link::status();
    ServiceView {
        connected: s.connected,
        inbox: s.counts.inbox,
        unread: s.counts.unread,
        archived: s.counts.archived,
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

struct Center {
    cc: ControlCenter,
}

impl Center {
    /// Sends what the UI asked for to the link thread.
    fn flush(&mut self) {
        for c in self.cc.take_commands() {
            match c {
                // The control center's own preferences: no service involved.
                // A new language applies at once: the window is rebuilt in it, still on
                // Settings (no restart).
                crate::bridge::UiCommand::SavePrefs(p, relang) => {
                    if crate::prefs::set(p).is_ok() && relang {
                        let lang = crate::tray::lang();
                        nlm_fluent::frame::set_cjk_ui(lang.cjk());
                        // The jump list's tasks follow the language.
                        crate::tray::post_jump_list();
                        drop(link::take_events());
                        self.cc = ControlCenter::new(lang, view(), utc_offset());
                        self.cc.show_settings(Instant::now());
                        let h = WINDOW.load(Ordering::Acquire);
                        if h != 0 {
                            win::set_title(h, &self.cc.title());
                            win::wake(h);
                        }
                    }
                }
                c => link::send(Command::Ui(c)),
            }
        }
    }
}

fn cx<'a>(e: &'a EventCx<'a>) -> Cx<'a> {
    Cx {
        w: e.w,
        h: e.h,
        dpi: e.dpi,
        shift: e.shift,
        measure: e.measure,
        now: e.now,
    }
}

impl App for Center {
    fn title(&self) -> String {
        self.cc.title()
    }

    fn paint(&mut self, p: &PaintCx) -> Frame {
        let c = Cx {
            w: p.w,
            h: p.h,
            dpi: p.dpi,
            shift: false,
            measure: p.measure,
            now: p.now,
        };
        self.cc.paint(&c, p.theme, p.backdrop)
    }

    fn mouse_move(&mut self, x: i32, y: i32, e: &EventCx) -> bool {
        self.cc.mouse_move(x, y, &cx(e))
    }

    fn mouse_down(&mut self, x: i32, y: i32, e: &EventCx) -> bool {
        self.cc.mouse_down(x, y, &cx(e))
    }

    fn mouse_up(&mut self, x: i32, y: i32, e: &EventCx) -> bool {
        let r = self.cc.mouse_up(x, y, &cx(e));
        self.flush();
        r
    }

    fn mouse_leave(&mut self) -> bool {
        self.cc.mouse_leave()
    }

    fn capture_lost(&mut self) -> bool {
        self.cc.capture_lost()
    }

    fn right_click(&mut self, x: i32, y: i32, e: &EventCx) -> bool {
        let r = self.cc.right_click(x, y, &cx(e));
        self.flush();
        r
    }

    fn wheel(&mut self, delta: i32, x: i32, y: i32, e: &EventCx) -> bool {
        self.cc.wheel(delta, x, y, &cx(e))
    }

    fn animating(&self, now: Instant) -> bool {
        self.cc.animating(now)
    }

    fn hand_cursor(&self, _x: i32, _y: i32) -> bool {
        self.cc.hand_cursor()
    }

    fn text_cursor(&self, _x: i32, _y: i32) -> bool {
        self.cc.text_cursor()
    }

    fn titlebar_client(&self, x: i32, y: i32) -> bool {
        self.cc.titlebar_client(x, y)
    }

    fn key(&mut self, k: &win::Key, e: &EventCx) -> win::KeyReply {
        let r = self.cc.key(k, &cx(e));
        self.flush();
        r
    }

    fn focus_lost(&mut self) -> bool {
        self.cc.focus_lost()
    }

    fn poll(&mut self) -> bool {
        let mut changed = self.cc.set_service(view());
        if let Some(p) = take_pending_page() {
            self.cc.show_page(p, Instant::now());
            changed = true;
        }
        for ev in link::take_events() {
            self.cc.apply(ev);
            changed = true;
        }
        self.flush();
        changed
    }

    fn closed(&mut self) {
        WINDOW.store(0, Ordering::Release);
        ALIVE.store(false, Ordering::Release);
        link::send(Command::CloseInbox);
    }
}

/// The control center exists or is being opened: answers to its requests are kept for it.
static ALIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the control center exists or is opening (any thread).
pub fn is_open() -> bool {
    ALIVE.load(Ordering::Acquire)
}

/// Opens the control center, or brings the open one to the front (UI thread).
pub fn open(lang: Lang) {
    let h = WINDOW.load(Ordering::Acquire);
    if h != 0 && win::is_open(h) {
        win::focus(h);
        return;
    }
    // Answers meant for a window that has since closed.
    drop(link::take_events());
    // Before the first requests go out, so their answers are kept.
    ALIVE.store(true, Ordering::Release);
    let mut center = Center {
        cc: ControlCenter::new(lang, view(), utc_offset()),
    };
    if let Some(p) = take_pending_page() {
        center.cc.show_page(p, Instant::now());
    }
    // The inbox page queues its first load; send it now.
    center.flush();
    let Some(h) = win::open(Box::new(center)) else {
        ALIVE.store(false, Ordering::Release);
        return;
    };
    {
        WINDOW.store(h, Ordering::Release);
        // Data published before the window existed would otherwise wait for the next change.
        win::wake(h);
    }
}

/// A page to show, picked up by the window at its next poll (or when it opens).
static PENDING_PAGE: std::sync::Mutex<Option<crate::ui::Page>> = std::sync::Mutex::new(None);

/// Opens the control center (or brings it to the front) on `page`.
pub fn open_page(lang: Lang, page: crate::ui::Page) {
    *PENDING_PAGE.lock().unwrap_or_else(|p| p.into_inner()) = Some(page);
    open(lang);
    let h = WINDOW.load(Ordering::Acquire);
    if h != 0 {
        win::wake(h);
    }
}

fn take_pending_page() -> Option<crate::ui::Page> {
    PENDING_PAGE.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// The service status or data changed (called on the UI thread).
pub fn status_changed() {
    let h = WINDOW.load(Ordering::Acquire);
    if h != 0 {
        win::wake(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window's notice of a lost capture reaches the control center.
    #[test]
    fn a_lost_capture_reaches_the_control_center() {
        let measure = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
        let e = EventCx {
            dpi: 96,
            shift: false,
            w: 1140,
            h: 860,
            measure: &measure,
            now: Instant::now(),
        };
        let mut center = Center {
            cc: ControlCenter::new(Lang::Zh, ServiceView::default(), 0),
        };
        assert!(!center.capture_lost(), "nothing held");
        assert!(center.mouse_down(60, 48 + 44 + 10, &e));
        assert!(center.capture_lost());
        assert!(!center.capture_lost(), "let go");
    }
}
