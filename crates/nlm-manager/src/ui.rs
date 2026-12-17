//! Control center: layout, painting and input, independent of Win32 (the window host lives in
//! `nlm_fluent::win`). Tested on any OS.

use crate::about::{AboutField, AboutHit, AboutPage};
use crate::bridge::{UiCommand, UiEvent};
use crate::form::{FormPage, Hit as FHit, Tone};
use crate::forward::{ForwardPage, FwdHit};
use crate::guard_page::{GField, GuardHit, GuardPage, Target as GuardTarget};
use crate::inbox::{InboxHit, InboxPage, Menu as InboxMenu};
use crate::nas::{NasField, NasHit, NasPage};
use crate::network::{Field as NetField, NetHit, NetworkPage};
use crate::overview::{OverField, OverHit, OverviewPage};
use crate::receivers::{Area, RField, RHit, ReceiversPage, Stored};
use crate::settings_home::{HomeField, HomeHit, SetSub, SettingsHome};
use crate::settings_search::{self as find, FindReply, Finder};
use crate::text::{tr, Lang};
use crate::ups::{UpsField, UpsHit, UpsPage};
use nlm_fluent::anim::{EaseInOut, TimedSpring};
use nlm_fluent::frame::{Align, Font, Frame, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput::{Key, KeyReply};
use nlm_fluent::theme::Theme;
use nlm_fluent::widgets::{self, NavItem, NavRail, RailHit};
use nlm_fluent::Rect;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Notifications,
    Forward,
    Nas,
    Ups,
    Network,
    Settings,
    About,
}

pub const PAGES: [Page; 8] = [
    Page::Overview,
    Page::Notifications,
    Page::Forward,
    Page::Nas,
    Page::Ups,
    Page::Network,
    Page::Settings,
    Page::About,
];

impl Page {
    fn glyph(self) -> char {
        match self {
            Page::Overview => '\u{E80F}',      // Home
            Page::Notifications => '\u{EA8F}', // Ringer
            Page::Forward => '\u{E724}',       // Send
            Page::Nas => '\u{EDA2}',           // HardDrive
            Page::Ups => '\u{E83F}',           // Battery10
            Page::Network => '\u{E839}',       // Ethernet
            Page::Settings => '\u{E713}',      // Setting
            Page::About => '\u{E946}',         // Info
        }
    }

    pub fn label(self, l: Lang) -> &'static str {
        match self {
            Page::Overview => tr(l, "總覽", "Overview"),
            Page::Notifications => tr(l, "通知中心", "Notifications"),
            Page::Forward => tr(l, "轉發", "Forwarding"),
            Page::Nas => tr(l, "NAS 狀態", "NAS status"),
            Page::Ups => tr(l, "UPS", "UPS"),
            Page::Network => tr(l, "直連網路", "Direct link"),
            Page::Settings => tr(l, "設定", "Settings"),
            Page::About => tr(l, "關於", "About"),
        }
    }

    /// Placeholder text for pages that are not built yet: (title, lines).
    fn planned(self, l: Lang) -> Option<(&'static str, &'static [&'static str])> {
        let _ = (self, l);
        None
    }
}

/// Per-event context (size of the UI area, DPI, text measurement, time).
pub struct Cx<'a> {
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
    /// Shift held (extends a text selection on click).
    pub shift: bool,
    pub measure: &'a dyn Measure,
    pub now: Instant,
}

/// What the control center shows about the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServiceView {
    pub connected: bool,
    pub inbox: i64,
    pub unread: i64,
    pub archived: i64,
}

/// The pages built with [`FormPage`] (input is routed the same way for all of them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fp {
    Ups,
    Nas,
    About,
    Over,
    Home,
    NasSet,
    Guard,
    UpsSet,
    Recv,
    Net,
}

macro_rules! on_fp {
    ($self:ident, $fp:expr, $p:ident, $wrap:ident, $unwrap:ident, $body:expr) => {
        match $fp {
            Fp::Ups => {
                #[allow(unused_variables)]
                let $wrap = Hit::Ups;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Ups(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.ups;
                $body
            }
            Fp::Nas => {
                #[allow(unused_variables)]
                let $wrap = Hit::Nas;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Nas(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.nas;
                $body
            }
            Fp::About => {
                #[allow(unused_variables)]
                let $wrap = Hit::About;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::About(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.about;
                $body
            }
            Fp::Over => {
                #[allow(unused_variables)]
                let $wrap = Hit::Over;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Over(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.over;
                $body
            }
            Fp::Home => {
                #[allow(unused_variables)]
                let $wrap = Hit::Home;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Home(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.home;
                $body
            }
            Fp::NasSet => {
                #[allow(unused_variables)]
                let $wrap = Hit::NasSet;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::NasSet(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.nas_set;
                $body
            }
            Fp::Guard => {
                #[allow(unused_variables)]
                let $wrap = Hit::Guard;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Guard(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.guard;
                $body
            }
            Fp::UpsSet => {
                #[allow(unused_variables)]
                let $wrap = Hit::UpsSet;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::UpsSet(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.ups_set;
                $body
            }
            Fp::Recv => {
                #[allow(unused_variables)]
                let $wrap = Hit::Recv;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Recv(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.recv;
                $body
            }
            Fp::Net => {
                #[allow(unused_variables)]
                let $wrap = Hit::Net;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Net(x)) => Some(x),
                    _ => None,
                };
                let $p = &mut $self.net;
                $body
            }
        }
    };
}
macro_rules! on_fp_ref {
    ($self:ident, $fp:expr, $p:ident, $wrap:ident, $unwrap:ident, $body:expr) => {
        match $fp {
            Fp::Ups => {
                #[allow(unused_variables)]
                let $wrap = Hit::Ups;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Ups(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.ups;
                $body
            }
            Fp::Nas => {
                #[allow(unused_variables)]
                let $wrap = Hit::Nas;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Nas(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.nas;
                $body
            }
            Fp::About => {
                #[allow(unused_variables)]
                let $wrap = Hit::About;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::About(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.about;
                $body
            }
            Fp::Over => {
                #[allow(unused_variables)]
                let $wrap = Hit::Over;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Over(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.over;
                $body
            }
            Fp::Home => {
                #[allow(unused_variables)]
                let $wrap = Hit::Home;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Home(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.home;
                $body
            }
            Fp::NasSet => {
                #[allow(unused_variables)]
                let $wrap = Hit::NasSet;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::NasSet(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.nas_set;
                $body
            }
            Fp::Guard => {
                #[allow(unused_variables)]
                let $wrap = Hit::Guard;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Guard(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.guard;
                $body
            }
            Fp::UpsSet => {
                #[allow(unused_variables)]
                let $wrap = Hit::UpsSet;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::UpsSet(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.ups_set;
                $body
            }
            Fp::Recv => {
                #[allow(unused_variables)]
                let $wrap = Hit::Recv;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Recv(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.recv;
                $body
            }
            Fp::Net => {
                #[allow(unused_variables)]
                let $wrap = Hit::Net;
                #[allow(unused_variables)]
                let $unwrap = |h: Option<Hit>| match h {
                    Some(Hit::Net(x)) => Some(x),
                    _ => None,
                };
                let $p = &$self.net;
                $body
            }
        }
    };
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Rail(RailHit),
    Inbox(InboxHit),
    Net(FHit<NetHit, NetField>),
    Fwd(FwdHit),
    Ups(FHit<UpsHit, UpsField>),
    Nas(FHit<NasHit, NasField>),
    About(FHit<AboutHit, AboutField>),
    Over(FHit<OverHit, OverField>),
    Home(FHit<HomeHit, HomeField>),
    NasSet(FHit<NasHit, NasField>),
    Guard(FHit<GuardHit, GField>),
    UpsSet(FHit<UpsHit, UpsField>),
    Recv(FHit<RHit, RField>),
    /// An upper level of the breadcrumb trail (doc §7.4), counted from the left.
    Crumb(u8),
    /// "Find a setting": the title-bar box, a result row, the rest of the results panel.
    Find,
    FindRow(u8),
    FindPanel,
}

/// Page switch length and rise, in design pixels (Tor ui-design §5.2).
const PAGE_IN_MS: u64 = 220;
const PAGE_RISE: i32 = 20;
/// A dialog's fade-in and rise (Tor ui-design §6.8).
const DIALOG_FADE_MS: u64 = 160;
const DIALOG_RISE: i32 = 18;

/// A settings sub-page slide in progress (Tor ui-design §5.2): the page we left stays drawn
/// while the new one travels; `dir` is +1 going into an area (new from the right), -1 back.
struct SubSlide {
    /// The page we left: rail index and settings area.
    from: (usize, SetSub),
    dir: i32,
    /// 0 → 1 on a critically damped spring.
    spring: TimedSpring,
}

/// The opening animation of a dialog: starts each time one appears (closed → open).
struct DialogAnim {
    open: bool,
    fade: EaseInOut,
    /// 0 → 1; the box is `(1 - value)` of [`DIALOG_RISE`] below its place.
    rise: TimedSpring,
}

impl DialogAnim {
    fn new() -> Self {
        Self {
            open: false,
            fade: EaseInOut::settled(),
            rise: TimedSpring::critical(1.0),
        }
    }

    /// Tells whether a dialog is showing in this frame; a new one restarts the animation.
    fn update(&mut self, open: bool, now: Instant) {
        if open && !self.open {
            self.fade = EaseInOut::start(now, DIALOG_FADE_MS);
            self.rise = TimedSpring::critical(0.0);
            self.rise.set_target(1.0, now);
        }
        self.open = open;
    }

    fn opacity(&self, now: Instant) -> f32 {
        self.fade.value(now)
    }

    /// How far below its place the box is, 0..=1 of the full rise.
    fn offset(&self, now: Instant) -> f32 {
        (1.0 - self.rise.value(now)).max(0.0)
    }

    fn animating(&self, now: Instant) -> bool {
        self.open && (!self.fade.done(now) || self.rise.animating(now))
    }
}

pub struct ControlCenter {
    lang: Lang,
    rail: NavRail,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    /// Page switch: fade in and rise from 20 px below over 220 ms (Tor ui-design §5.2).
    page_in: EaseInOut,
    dialog: DialogAnim,
    slide: Option<SubSlide>,
    service: ServiceView,
    inbox: InboxPage,
    recv: ReceiversPage,
    net: NetworkPage,
    fwd: ForwardPage,
    ups: UpsPage,
    nas: NasPage,
    about: AboutPage,
    over: OverviewPage,
    home: SettingsHome,
    nas_set: NasPage,
    guard: GuardPage,
    ups_set: UpsPage,
    /// The area of the Settings page shown.
    set_sub: SetSub,
    /// Where in-page links came from (page, settings area, scroll), newest last: the back
    /// arrow returns there ("previous page", not "one level up"). Cleared by the rail.
    history: Vec<(usize, SetSub, i32)>,
    /// "Find a setting" in the title bar of the Settings page.
    find: Finder,
}

/// The form page that shows a settings area.
fn fp_of(sub: SetSub) -> Fp {
    match sub {
        SetSub::Home => Fp::Home,
        SetSub::Nas => Fp::NasSet,
        SetSub::Guard => Fp::Guard,
        SetSub::Ups => Fp::UpsSet,
        SetSub::Senders
        | SetSub::Smtp
        | SetSub::Syslog
        | SetSub::Snmp
        | SetSub::Webhook
        | SetSub::Ntp
        | SetSub::Retention => Fp::Recv,
    }
}

/// The part of the receivers page that shows a settings area, if it is one.
fn area_of(sub: SetSub) -> Option<Area> {
    Some(match sub {
        SetSub::Senders => Area::Senders,
        SetSub::Smtp => Area::Smtp,
        SetSub::Syslog => Area::Syslog,
        SetSub::Snmp => Area::Snmp,
        SetSub::Webhook => Area::Webhook,
        SetSub::Ntp => Area::Ntp,
        SetSub::Retention => Area::Retention,
        SetSub::Home | SetSub::Nas | SetSub::Ups | SetSub::Guard => return None,
    })
}

impl ControlCenter {
    /// `utc_offset`: seconds east of UTC, for local times.
    pub fn new(lang: Lang, service: ServiceView, utc_offset: i64) -> Self {
        let items = PAGES
            .iter()
            .map(|p| NavItem {
                glyph: p.glyph(),
                label: p.label(lang).to_string(),
            })
            .collect();
        Self {
            lang,
            rail: NavRail::new(items),
            hover: None,
            pressed: None,
            page_in: EaseInOut::settled(),
            dialog: DialogAnim::new(),
            slide: None,
            service: ServiceView::default(),
            inbox: InboxPage::new(lang, utc_offset),
            recv: ReceiversPage::new(lang),
            net: NetworkPage::new(lang),
            fwd: ForwardPage::new(lang),
            ups: {
                let mut u = UpsPage::new(lang);
                u.utc_offset = utc_offset;
                u
            },
            nas: NasPage::new(lang),
            about: AboutPage::new(lang),
            over: {
                let mut o = OverviewPage::new(lang);
                o.utc_offset = utc_offset;
                o
            },
            home: {
                let mut h = SettingsHome::new(lang);
                h.prefs = crate::prefs::get();
                h
            },
            nas_set: NasPage::settings(lang),
            guard: {
                let mut g = GuardPage::new(lang);
                g.utc_offset = utc_offset;
                g
            },
            ups_set: UpsPage::settings(lang),
            set_sub: SetSub::Home,
            history: Vec::new(),
            find: Finder::default(),
        }
        .with_service(service)
    }

    /// Commands produced by the UI since the last call (to be sent to the service).
    pub fn take_commands(&mut self) -> Vec<UiCommand> {
        let mut v = std::mem::take(&mut self.inbox.commands);
        v.append(&mut self.recv.commands);
        v.append(&mut self.net.commands);
        v.append(&mut self.fwd.commands);
        if let Some((p, restart)) = self.home.changed.take() {
            v.push(UiCommand::SavePrefs(p, restart));
        }
        v.append(&mut self.ups.cmds);
        v.append(&mut self.nas.cmds);
        v.append(&mut self.about.cmds);
        v.append(&mut self.over.cmds);
        v.append(&mut self.nas_set.cmds);
        v.append(&mut self.guard.cmds);
        v.append(&mut self.ups_set.cmds);
        v
    }

    /// Data or an answer from the service.
    pub fn apply(&mut self, ev: UiEvent) {
        self.over.apply(&ev);
        self.apply_inner(ev);
        self.refresh_summaries();
    }

    /// The state lines of the Settings list.
    fn refresh_summaries(&mut self) {
        let l = self.lang;
        let mut m = std::collections::HashMap::new();
        for (a, st) in self.recv.summaries() {
            let sub = match a {
                Area::Smtp => SetSub::Smtp,
                Area::Syslog => SetSub::Syslog,
                Area::Snmp => SetSub::Snmp,
                Area::Ntp => SetSub::Ntp,
                _ => SetSub::Webhook,
            };
            m.insert(sub, st);
        }
        if let Some(st) = self.ups_set.status() {
            use nlm_core::ups::UpsLink;
            let line = match &st.link {
                UpsLink::Connected => (format!("{}{}", tr(l, "已連線：", "Connected: "), st.target), Tone::Ok),
                UpsLink::Failed(e) => (format!("{}{e}", tr(l, "無法連線：", "Cannot connect: ")), Tone::Err),
                UpsLink::Connecting => (tr(l, "連線中…", "Connecting…").into(), Tone::Caution),
                UpsLink::Off => (tr(l, "未監控", "Not monitoring").into(), Tone::Muted),
            };
            m.insert(SetSub::Ups, line);
        }
        if let Some(st) = self.nas_set.link() {
            use nlm_core::nas::NasLink;
            let line = match st {
                NasLink::Connected => (tr(l, "已連線", "Connected").into(), Tone::Ok),
                NasLink::Failed(e) => (format!("{}{e}", tr(l, "無法讀取：", "Cannot read: ")), Tone::Err),
                NasLink::Connecting => (tr(l, "連線中…", "Connecting…").into(), Tone::Caution),
                NasLink::Off => (tr(l, "未啟用", "Off").into(), Tone::Muted),
            };
            m.insert(SetSub::Nas, line);
        }
        self.home.summary = m;
    }

    fn apply_inner(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Overview(_) => {}
            UiEvent::Inbox(items) => self.inbox.set_data(items),
            UiEvent::Network(_) | UiEvent::Dhcp(_) => self.net.apply(ev),
            // Either page may have asked; each one knows whether it is waiting.
            UiEvent::NetworkApplied(r) => {
                self.net.apply(UiEvent::NetworkApplied(r.clone()));
                self.fwd.apply(UiEvent::NetworkApplied(r.clone()));
                self.ups.apply(UiEvent::NetworkApplied(r.clone()));
                self.nas.apply(UiEvent::NetworkApplied(r.clone()));
                self.about.apply(UiEvent::NetworkApplied(r.clone()));
                self.nas_set.apply(UiEvent::NetworkApplied(r.clone()));
                self.guard.apply(UiEvent::NetworkApplied(r.clone()));
                self.ups_set.apply(UiEvent::NetworkApplied(r.clone()));
                self.recv.apply(UiEvent::NetworkApplied(r));
            }
            UiEvent::Error(e) => {
                self.net.apply(UiEvent::Error(e.clone()));
                self.fwd.apply(UiEvent::Error(e.clone()));
                self.ups.apply(UiEvent::Error(e.clone()));
                self.nas.apply(UiEvent::Error(e.clone()));
                self.about.apply(UiEvent::Error(e.clone()));
                self.nas_set.apply(UiEvent::Error(e.clone()));
                self.guard.apply(UiEvent::Error(e.clone()));
                self.ups_set.apply(UiEvent::Error(e.clone()));
                self.recv.apply(UiEvent::Error(e));
            }
            UiEvent::Forward(_) | UiEvent::ForwardStatus(_) | UiEvent::ChannelTested(..) => self.fwd.apply(ev),
            UiEvent::Ups(_)
            | UiEvent::UpsStatus(_)
            | UiEvent::UpsHistory(..)
            | UiEvent::UpsRecent(_)
            | UiEvent::UpsTested(_)
            | UiEvent::UpsScanned(_)
            | UiEvent::UpsNames(_)
            | UiEvent::UpsCommands(_)
            | UiEvent::UpsRan(_) => {
                self.ups_set.apply(ev.clone());
                self.ups.apply(ev);
            }
            UiEvent::UpsCalibrationReset(_) => self.ups_set.apply(ev),
            UiEvent::Guard(_) => self.guard.apply(ev),
            UiEvent::Nas(_) | UiEvent::NasStatus(_) | UiEvent::NasTested(_) => {
                self.nas_set.apply(ev.clone());
                self.nas.apply(ev);
            }
            UiEvent::Updates(_) | UiEvent::UpdateChecked(_) | UiEvent::UpdateInstalled(_) => self.about.apply(ev),
            UiEvent::SmtpStatus(_)
            | UiEvent::SyslogStatus(_)
            | UiEvent::SnmpStatus(_)
            | UiEvent::WebhookStatus(_)
            | UiEvent::NtpStatus(_) => {
                self.fwd.apply(ev.clone());
                self.recv.apply(ev);
            }
            other => self.recv.apply(other),
        }
    }

    fn with_service(mut self, v: ServiceView) -> Self {
        self.set_service(v);
        self
    }

    /// New service status; returns whether anything visible changed.
    pub fn set_service(&mut self, v: ServiceView) -> bool {
        if v == self.service {
            return false;
        }
        let reconnected = v.connected && !self.service.connected;
        self.service = v;
        self.recv.connected = v.connected;
        self.fwd.connected = v.connected;
        self.ups.connected = v.connected;
        self.nas.connected = v.connected;
        self.about.connected = v.connected;
        self.over.connected = v.connected;
        self.net.connected = v.connected;
        self.nas_set.connected = v.connected;
        self.guard.connected = v.connected;
        self.ups_set.connected = v.connected;
        self.over.service = v;
        self.recv.stored = Stored {
            inbox: v.inbox,
            unread: v.unread,
            archived: v.archived,
        };
        // The first load may have failed while the service was down.
        if reconnected && !self.recv.loaded() {
            self.recv.load();
        }
        if reconnected && self.page() == Page::Overview {
            self.over.load();
        }
        true
    }

    fn panel(&self, w: i32, h: i32, dpi: u32, now: Instant) -> Rect {
        let rail_w = self.rail.width(dpi, now);
        Rect::new(rail_w, 0, (w - rail_w).max(0), h)
    }

    /// The form page shown now, if the page is one.
    fn fp(&self) -> Option<Fp> {
        match self.page() {
            Page::Ups => Some(Fp::Ups),
            Page::Nas => Some(Fp::Nas),
            Page::About => Some(Fp::About),
            Page::Overview => Some(Fp::Over),
            Page::Network => Some(Fp::Net),
            Page::Settings => Some(fp_of(self.set_sub)),
            _ => None,
        }
    }

    fn in_settings_area(&self) -> bool {
        self.page() == Page::Settings && self.set_sub != SetSub::Home
    }

    /// The title as a breadcrumb trail (doc §7.4): (rect, text, clickable). At most three
    /// levels; one level is a plain page title. A settings area starts with "設定"; a page
    /// reached through a link starts with the page it came from.
    fn crumbs(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Vec<(Rect, String, bool)> {
        let l = self.lang;
        let came_from = self.history.last().map(|&(i, sub, _)| {
            if PAGES[i] == Page::Settings && sub != SetSub::Home {
                (sub.title(l).to_string(), Some(sub))
            } else {
                (PAGES[i].label(l).to_string(), None)
            }
        });
        let mut names: Vec<String> = Vec::new();
        if self.in_settings_area() {
            names.push(self.page().label(l).into());
            // The area it was linked from, unless that is the page itself or the top.
            if let Some((t, Some(sub))) = &came_from {
                if *sub != self.set_sub && self.history.last().is_some_and(|h| PAGES[h.0] == Page::Settings) {
                    names.push(t.clone());
                }
            }
            names.push(self.set_sub.title(l).into());
        } else {
            if let Some((t, _)) = came_from {
                names.push(t);
            }
            names.push(self.page().label(l).into());
        }
        let y = scale(m::PAGE_TITLE_Y, dpi) - scale(6, dpi);
        let h = scale(36, dpi);
        let sep = ms.text_width("›", Font::Hero) + 2 * scale(6, dpi);
        let mut x = panel.x + scale(m::CONTENT_LEFT_PAD, dpi);
        let last = names.len() - 1;
        names
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let w = ms.text_width(&t, Font::Hero) + scale(4, dpi);
                let r = Rect::new(x, y, w, h);
                x += w + sep;
                (r, t, i < last)
            })
            .collect()
    }

    /// An upper level of the trail was clicked: the first one of a settings area goes to
    /// the top of Settings and forgets the trail; any other goes back one step.
    fn crumb(&mut self, i: u8, now: Instant) {
        if i == 0 && self.in_settings_area() {
            self.history.clear();
            self.open_settings(SetSub::Home, now);
        } else {
            self.back(now);
        }
    }

    /// Opens an area of the Settings page.
    fn open_settings(&mut self, sub: SetSub, now: Instant) {
        // Between the top level and an area the content slides (Tor ui-design §5.2); from
        // another rail page (its fade-in still running) or between areas it only fades.
        let from = self.set_sub;
        let slides = self.page() == Page::Settings
            && self.page_in.done(now)
            && from != sub
            && (from == SetSub::Home || sub == SetSub::Home);
        if slides {
            let mut spring = TimedSpring::critical(0.0);
            spring.set_target(1.0, now);
            let dir = if sub == SetSub::Home { -1 } else { 1 };
            self.slide = Some(SubSlide {
                from: (self.rail.selected, from),
                dir,
                spring,
            });
        } else {
            self.slide = None;
            self.page_in = EaseInOut::start(now, PAGE_IN_MS);
        }
        self.set_sub = sub;
        self.recv.page_blur();
        self.nas_set.page_blur();
        self.guard.page_blur();
        self.ups_set.page_blur();
        match sub {
            SetSub::Home => {}
            SetSub::Senders
            | SetSub::Smtp
            | SetSub::Syslog
            | SetSub::Snmp
            | SetSub::Webhook
            | SetSub::Ntp
            | SetSub::Retention => {
                self.recv.area = area_of(sub).unwrap_or(Area::Retention);
                self.recv.form_mut().scroll = 0;
                self.recv.load();
            }
            SetSub::Nas => self.nas_set.load(),
            SetSub::Guard => self.guard.load(),
            SetSub::Ups => self.ups_set.load(),
        }
    }

    pub fn page(&self) -> Page {
        PAGES[self.rail.selected]
    }

    pub fn title(&self) -> String {
        tr(self.lang, "NasLanManager 控制中心", "NasLanManager Control Center").to_string()
    }

    pub fn animating(&self, now: Instant) -> bool {
        let glide = self
            .fp()
            .is_some_and(|fp| on_fp_ref!(self, fp, p, _w, _u, p.form().animating(now)));
        self.rail.animating(now)
            || !self.page_in.done(now)
            || self.dialog.animating(now)
            || self.slide.as_ref().is_some_and(|s| s.spring.animating(now))
            || self.inbox.animating(now)
            || self.fwd.animating(now)
            || self.find.animating(now)
            || glide
    }

    fn hit(&self, x: i32, y: i32, cx: &Cx) -> Option<Hit> {
        // "Find a setting": the box and the results panel hanging over the page.
        if self.page() == Page::Settings {
            if self.find.field.is_some_and(|r| r.contains(x, y)) {
                return Some(Hit::Find);
            }
            if self.find.panel_rect(cx.dpi).is_some_and(|p| p.contains(x, y)) {
                return Some(match self.find.row_at(x, y, cx.dpi) {
                    Some(i) => Hit::FindRow(i as u8),
                    None => Hit::FindPanel,
                });
            }
        }
        // While a dialog is open the rail (dimmed) takes no clicks.
        let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
        if !panel.contains(x, y) && self.modal_open(panel, cx.dpi, cx.measure) {
            return None;
        }
        if let Some(r) = self.rail.hit(x, y, cx.dpi, cx.now) {
            return Some(Hit::Rail(r));
        }
        if self.page() == Page::Notifications {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            return self.inbox.hit(x, y, panel, cx.dpi, cx.measure).map(Hit::Inbox);
        }
        {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            for (i, (r, _, up)) in self.crumbs(panel, cx.dpi, cx.measure).into_iter().enumerate() {
                if up && r.contains(x, y) {
                    return Some(Hit::Crumb(i as u8));
                }
            }
        }
        if self.page() == Page::Forward {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            return self.fwd.hit(x, y, panel, cx.dpi, cx.measure).map(Hit::Fwd);
        }
        let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
        let (dpi, ms) = (cx.dpi, cx.measure);
        let fp = self.fp()?;
        on_fp_ref!(self, fp, p, wrap, _u, p.page_hit(x, y, panel, dpi, ms).map(wrap))
    }

    pub fn mouse_move(&mut self, x: i32, y: i32, cx: &Cx) -> bool {
        {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            let (dpi, ms) = (cx.dpi, cx.measure);
            let pressed = self.pressed;
            let moved = match self.fp() {
                Some(fp) => on_fp!(
                    self,
                    fp,
                    p,
                    _w,
                    un,
                    match un(pressed) {
                        // Page scroll bar, text selection, and a page's own draggables
                        // (e.g. a list's scroll bar) when it handles them.
                        Some(h @ (FHit::Scrollbar | FHit::Input(_) | FHit::Do(_))) => {
                            Some(p.page_drag(h, x, y, panel, dpi, ms))
                        }
                        _ => None,
                    }
                ),
                None => None,
            };
            if let Some(m) = moved {
                return m;
            }
        }
        if let Some(Hit::Fwd(FwdHit::Scrollbar)) = self.pressed {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            return self.fwd.scroll_drag(y, panel, cx.dpi, cx.measure);
        }
        if let Some(Hit::Fwd(FwdHit::Input(f))) = self.pressed {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            return self.fwd.drag(f, x, panel, cx.dpi, cx.measure);
        }
        if let (Some(Hit::Find), Some(r)) = (self.pressed, self.find.field) {
            self.find.input.click(x, r, true, cx.dpi, cx.measure);
            return true;
        }
        if let Some(Hit::Inbox(InboxHit::Scrollbar | InboxHit::Search)) = self.pressed {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            return self.inbox.drag(x, y, panel, cx.dpi, cx.measure);
        }
        let menu = self.page() == Page::Notifications && self.inbox.menu_hover(x, y, cx.dpi);
        // Chart read-outs and menus follow the pointer.
        let pointer = match self.fp() {
            Some(fp) => {
                let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
                let (dpi, ms) = (cx.dpi, cx.measure);
                on_fp!(self, fp, p, _w, _u, p.page_pointer(x, y, panel, dpi, ms))
            }
            None => false,
        };
        let h = self.hit(x, y, cx);
        // The pointer selects the result under it.
        if let Some(Hit::FindRow(i)) = h {
            self.find.sel = i as usize;
        }
        (std::mem::replace(&mut self.hover, h) != h) || menu || pointer
    }

    pub fn mouse_down(&mut self, x: i32, y: i32, cx: &Cx) -> bool {
        // An open pop-up menu: a press on an item is remembered (it acts on release); a press
        // anywhere else only closes the menu (doc §9).
        if self.page() == Page::Notifications && self.inbox.menu_open() {
            match self.hit(x, y, cx) {
                Some(Hit::Inbox(InboxHit::MenuItem(i))) => {
                    self.inbox.menu_press(i, cx.now);
                    self.pressed = Some(Hit::Inbox(InboxHit::MenuItem(i)));
                }
                _ => {
                    self.inbox.close_menu();
                    self.pressed = None;
                }
            }
            return true;
        }
        self.pressed = self.hit(x, y, cx);
        match self.pressed {
            Some(Hit::Find) => {
                self.find.focus = true;
                if let Some(r) = self.find.field {
                    self.find.input.click(x, r, cx.shift, cx.dpi, cx.measure);
                }
                self.find.sync(cx.now);
                return true;
            }
            // A result acts on release.
            Some(Hit::FindRow(_) | Hit::FindPanel) => return true,
            _ => {}
        }
        let mut dirty = self.pressed.is_some() | self.find.blur();
        if self.page() == Page::Notifications {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            let ih = match self.pressed {
                Some(Hit::Inbox(h)) => Some(h),
                _ => None,
            };
            dirty |= self.inbox.pointer_down(ih, x, y, panel, cx.dpi, cx.measure);
        }
        if self.page() == Page::Forward {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            let fh = match self.pressed {
                Some(Hit::Fwd(h)) => Some(h),
                _ => None,
            };
            dirty |= self.fwd.pointer_down(fh, x, cx.shift, panel, cx.dpi, cx.measure);
            if fh == Some(FwdHit::Scrollbar) {
                dirty |= self.fwd.scroll_press(y, panel, cx.dpi, cx.measure);
            }
        }
        {
            let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
            let (shift, dpi, ms) = (cx.shift, cx.dpi, cx.measure);
            let pressed = self.pressed;
            if let Some(fp) = self.fp() {
                dirty |= on_fp!(
                    self,
                    fp,
                    p,
                    _w,
                    un,
                    p.page_down(un(pressed), x, y, shift, panel, dpi, ms)
                );
            }
        }
        dirty
    }

    pub fn key(&mut self, k: &Key, cx: &Cx) -> KeyReply {
        if self.page() == Page::Settings && self.find.focus {
            let reply = self.find.key(k, cx.now);
            // The index is built for the first query (and again after it was cleared).
            if self.find.index.is_none() && !self.find.query().trim().is_empty() {
                self.find.index = Some(self.find_index(cx.dpi, cx.measure));
            }
            let repaint = KeyReply {
                repaint: true,
                clipboard: None,
            };
            match reply {
                FindReply::Ignored => {}
                FindReply::Repaint | FindReply::Changed => return repaint,
                FindReply::Clipboard(t) => {
                    return KeyReply {
                        repaint: true,
                        clipboard: Some(t),
                    }
                }
                FindReply::Open(e) => {
                    self.open_found(&e, cx);
                    return repaint;
                }
            }
        }
        match self.page() {
            Page::Notifications => self.inbox.key(k),
            Page::Forward => self.fwd.key(k),
            _ => match self.fp() {
                Some(fp) => on_fp!(self, fp, p, _w, _u, p.page_key(k)),
                None => KeyReply::default(),
            },
        }
    }

    pub fn focus_lost(&mut self) -> bool {
        let a = self.net.page_blur();
        let b = self.recv.page_blur()
            | self.fwd.blur()
            | self.ups.page_blur()
            | self.nas.page_blur()
            | self.about.page_blur()
            | self.nas_set.page_blur()
            | self.guard.page_blur()
            | self.ups_set.page_blur()
            | self.over.page_blur();
        let c = self.inbox.blur() | self.inbox.close_menu() | self.find.blur();
        self.inbox.release();
        a || b || c
    }

    pub fn text_cursor(&self) -> bool {
        matches!(
            self.hover,
            Some(Hit::Net(FHit::Input(_)))
                | Some(Hit::Recv(FHit::Input(_)))
                | Some(Hit::Fwd(FwdHit::Input(_)))
                | Some(Hit::Ups(FHit::Input(_)))
                | Some(Hit::Nas(FHit::Input(_)))
                | Some(Hit::About(FHit::Input(_)))
                | Some(Hit::NasSet(FHit::Input(_)))
                | Some(Hit::Guard(FHit::Input(_)))
                | Some(Hit::UpsSet(FHit::Input(_)))
                | Some(Hit::Inbox(InboxHit::Search))
                | Some(Hit::Find)
        )
    }

    /// Right click: a zoomed UPS history chart goes back to its whole range.
    pub fn right_click(&mut self, x: i32, y: i32, cx: &Cx) -> bool {
        let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
        if self.page() != Page::Ups || !panel.contains(x, y) || self.modal_open(panel, cx.dpi, cx.measure) {
            return false;
        }
        self.ups.unzoom()
    }

    /// Buttons act on release, and only when released over the pressed target (doc §9).
    pub fn mouse_up(&mut self, x: i32, y: i32, cx: &Cx) -> bool {
        self.inbox.release();
        self.net.page_release();
        self.recv.page_release();
        self.fwd.release();
        self.ups.page_release();
        self.nas.page_release();
        self.about.page_release();
        self.over.page_release();
        self.home.page_release();
        self.nas_set.page_release();
        self.guard.page_release();
        self.ups_set.page_release();
        let Some(p) = self.pressed.take() else { return false };
        if self.hit(x, y, cx) == Some(p) {
            match p {
                Hit::Rail(RailHit::Toggle) => self.rail.toggle(cx.now),
                Hit::Rail(RailHit::Item(i)) => {
                    self.history.clear();
                    self.go(i, cx.now);
                }
                Hit::Inbox(InboxHit::MenuButton(m)) => {
                    let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
                    self.inbox.toggle_menu(m, panel, cx.dpi, cx.measure, cx.now);
                }
                Hit::Inbox(h) => {
                    self.inbox.click(h);
                    if std::mem::take(&mut self.inbox.confirm_pending) {
                        let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
                        self.inbox
                            .toggle_menu(InboxMenu::ConfirmDelete, panel, cx.dpi, cx.measure, cx.now);
                    }
                }
                Hit::Recv(h) => self.recv.page_up(h),
                Hit::Net(h) => self.net.page_up(h),
                Hit::Fwd(h) => self.fwd.click(h),
                Hit::Ups(h) => self.ups.page_up(h),
                Hit::Nas(h) => self.nas.page_up(h),
                Hit::About(h) => self.about.page_up(h),
                Hit::NasSet(h) => self.nas_set.page_up(h),
                Hit::Guard(h) => {
                    self.guard.page_up(h);
                    match self.guard.goto.take() {
                        Some(GuardTarget::Sub(sub)) => {
                            self.follow(self.rail.selected, sub, cx.now);
                        }
                        Some(GuardTarget::Network) => {
                            if let Some(i) = PAGES.iter().position(|p| *p == Page::Network) {
                                self.follow(i, self.set_sub, cx.now);
                            }
                        }
                        None => {}
                    }
                }
                Hit::UpsSet(h) => self.ups_set.page_up(h),
                Hit::Home(h) => {
                    self.home.page_up(h);
                    if let Some(sub) = self.home.goto.take() {
                        self.follow(self.rail.selected, sub, cx.now);
                    }
                }
                Hit::Crumb(i) => self.crumb(i, cx.now),
                Hit::FindRow(i) => {
                    if let Some(e) = self.find.hits().get(i as usize).map(|e| (*e).clone()) {
                        self.open_found(&e, cx);
                    }
                }
                Hit::Find | Hit::FindPanel => {}
                Hit::Over(h) => {
                    self.over.page_up(h);
                    if let Some(p) = self.over.goto.take() {
                        if let Some(i) = PAGES.iter().position(|x| *x == p) {
                            self.follow(i, self.set_sub, cx.now);
                        }
                    }
                }
            }
        }
        true
    }

    /// The page shows a dialog (edit card, channel or rule editor).
    fn modal_open(&self, panel: Rect, dpi: u32, m: &dyn Measure) -> bool {
        if self.page() == Page::Forward {
            return self.fwd.has_dialog();
        }
        self.fp()
            .is_some_and(|fp| on_fp_ref!(self, fp, p, _w, _u, p.modal(panel, dpi, m).is_some()))
    }

    /// Records where we are before following an in-page link.
    fn remember(&mut self) {
        let scroll = self
            .fp()
            .map(|fp| on_fp_ref!(self, fp, p, _w, _u, p.form().scroll))
            .unwrap_or(0);
        let here = (self.rail.selected, self.set_sub, scroll);
        if self.history.last().map(|h| (h.0, h.1)) != Some((here.0, here.1)) {
            self.history.push(here);
            if self.history.len() > 32 {
                self.history.remove(0);
            }
        }
    }

    /// The back arrow: the page the last link was followed from, where it was scrolled to;
    /// without one, a settings area goes up to the Settings page.
    fn back(&mut self, now: Instant) {
        let Some((i, sub, scroll)) = self.history.pop() else {
            self.open_settings(SetSub::Home, now);
            return;
        };
        self.navigate(i, sub, -1, now);
        if let Some(fp) = self.fp() {
            on_fp!(self, fp, p, _w, _u, p.form_mut().scroll = scroll);
        }
    }

    /// Follows a link in a page's content one level deeper (Tor ui-design §5.2): the content
    /// slides in from the right, also when the link leads to another rail page, and the
    /// breadcrumb stays in place (it is not faded out and in again).
    fn follow(&mut self, i: usize, sub: SetSub, now: Instant) {
        self.remember();
        self.navigate(i, sub, 1, now);
    }

    /// Goes to rail page `i` (area `sub` when it is Settings), sliding by `dir` (+1 deeper,
    /// -1 back) when the page we are on has finished appearing.
    fn navigate(&mut self, i: usize, sub: SetSub, dir: i32, now: Instant) {
        let sub = if PAGES[i] == Page::Settings { sub } else { self.set_sub };
        let from = (self.rail.selected, self.set_sub);
        let slides = self.page_in.done(now) && from != (i, sub);
        if i != self.rail.selected {
            self.go(i, now);
        }
        if PAGES[i] == Page::Settings {
            self.open_settings(sub, now);
        }
        if slides {
            self.page_in = EaseInOut::settled();
            let mut spring = TimedSpring::critical(0.0);
            spring.set_target(1.0, now);
            self.slide = Some(SubSlide { from, dir, spring });
        }
    }

    /// Switches to page `i` of the rail and loads what it shows.
    /// Shows `page` (from outside: the jump list, a second start).
    pub fn show_page(&mut self, page: Page, now: Instant) {
        if page == Page::Settings {
            self.show_settings(now);
            return;
        }
        self.history.clear();
        if let Some(i) = PAGES.iter().position(|p| *p == page) {
            self.go(i, now);
        }
    }

    /// Shows the Settings page's first level.
    pub fn show_settings(&mut self, now: Instant) {
        self.history.clear();
        if let Some(i) = PAGES.iter().position(|p| *p == Page::Settings) {
            self.go(i, now);
        }
        self.open_settings(SetSub::Home, now);
    }

    fn go(&mut self, i: usize, now: Instant) {
        if i == self.rail.selected {
            return;
        }
        self.slide = None;
        self.inbox.close_menu();
        self.find.blur();
        self.net.page_blur();
        self.recv.page_blur();
        self.fwd.blur();
        self.ups.page_blur();
        self.nas.page_blur();
        self.about.page_blur();
        self.over.page_blur();
        self.rail.select(i, now);
        self.page_in = EaseInOut::start(now, PAGE_IN_MS);
        match PAGES[i] {
            Page::Notifications => self.inbox.commands.push(UiCommand::Load(self.inbox.query())),
            Page::Settings => self.open_settings(SetSub::Home, now),
            Page::Network => self.net.load(),
            Page::Forward => self.fwd.load(),
            Page::Ups => self.ups.load(),
            Page::Nas => self.nas.load(),
            Page::About => self.about.load(),
            Page::Overview => self.over.load(),
        }
    }

    pub fn wheel(&mut self, delta: i32, x: i32, y: i32, cx: &Cx) -> bool {
        let panel = self.panel(cx.w, cx.h, cx.dpi, cx.now);
        match self.page() {
            Page::Notifications => self.inbox.wheel(delta, x, y, panel, cx.dpi, cx.measure),
            _ if self.fp().is_some() => {
                let (dpi, ms) = (cx.dpi, cx.measure);
                let fp = self.fp().unwrap_or(Fp::Over);
                let moved = on_fp!(self, fp, p, _w, _u, p.page_wheel(delta, panel, dpi, ms));
                if moved {
                    self.hover = self.hit(x, y, cx);
                }
                moved
            }
            Page::Forward => {
                let moved = self.fwd.wheel(delta, panel, cx.dpi, cx.measure);
                if moved {
                    self.hover = self.hit(x, y, cx);
                }
                moved
            }
            Page::Network | Page::Settings | Page::Ups | Page::Nas | Page::About | Page::Overview => {
                let _ = panel;
                let moved = false;
                if moved {
                    // What is under the pointer changed.
                    self.hover = self.hit(x, y, cx);
                }
                moved
            }
        }
    }

    pub fn mouse_leave(&mut self) -> bool {
        self.pressed = None;
        self.hover.take().is_some()
    }

    pub fn hand_cursor(&self) -> bool {
        matches!(self.hover, Some(h) if h != Hit::Inbox(InboxHit::List)
            && h != Hit::Inbox(InboxHit::Search)
            && h != Hit::Find
            && h != Hit::FindPanel
            && h != Hit::Net(FHit::Area)
            && h != Hit::Fwd(FwdHit::Area)
            && !matches!(h, Hit::Ups(FHit::Area | FHit::Input(_)) | Hit::Nas(FHit::Area | FHit::Input(_)) | Hit::About(FHit::Area | FHit::Input(_)) | Hit::Over(FHit::Area | FHit::Input(_)))
            && !matches!(h, Hit::Home(FHit::Area) | Hit::NasSet(FHit::Area | FHit::Input(_)) | Hit::UpsSet(FHit::Area | FHit::Input(_)) | Hit::Guard(FHit::Area | FHit::Input(_)))
            && !matches!(h, Hit::Net(FHit::Input(_)) | Hit::Recv(FHit::Area | FHit::Input(_)) | Hit::Fwd(FwdHit::Input(_))))
    }

    pub fn paint(&mut self, cx: &Cx, t: &Theme, backdrop: bool) -> Frame {
        let (w, h, dpi, now) = (cx.w, cx.h, cx.dpi, cx.now);
        let mut f = Frame::default();
        let rail_w = self.rail.width(dpi, now);

        // Content panel: rounded top-left corner, tinted over Mica (doc §4).
        let panel = Rect::new(rail_w, 0, (w - rail_w).max(0), h);
        let panel_alpha = if backdrop { 0xB4 as f32 / 255.0 } else { 1.0 };
        let r = scale(m::PANEL_RADIUS, dpi) as f32;
        f.round_rect_ex(
            panel,
            [r, 0.0, 0.0, 0.0],
            t.win_bg,
            panel_alpha,
            Some((t.card_border, 1.0, 1.0)),
        );

        let rail_hover = match self.hover {
            Some(Hit::Rail(r)) => Some(r),
            _ => None,
        };
        let rail_pressed = match self.pressed {
            Some(Hit::Rail(r)) => Some(r),
            _ => None,
        };
        self.rail.set_hover(rail_hover.or(rail_pressed), now);
        self.rail.paint(&mut f, t, dpi, now, rail_hover, rail_pressed);
        // A dialog dims the whole window: the page does its part, this the rail and the
        // title bar (above y = 0 once the host moves the frame under its title).
        let modal = self.modal_open(panel, dpi, cx.measure);
        self.dialog.update(modal, now);
        let dialog_fade = self.dialog.opacity(now);
        if modal {
            let a = nlm_fluent::widgets::scrim_alpha(t) * dialog_fade;
            let up = scale(80, dpi);
            f.rect(Rect::new(0, -up, panel.x, cx.h + up), 0x000000, a);
            f.rect(Rect::new(panel.x, -up, panel.w, up), 0x000000, a);
        }

        // Page content: fades in and rises after a page switch (Tor ui-design §5.2).
        let appear = self.page_in.value(now);
        let slide = ((1.0 - appear) * scale(PAGE_RISE, dpi) as f32).round() as i32;
        f.clip(Some(panel.inflate(-1)));
        if self.slide.as_ref().is_some_and(|sl| !sl.spring.animating(now)) {
            self.slide = None;
        }
        let mut page = self.paint_content(cx, panel, t, dialog_fade);
        if let Some(sl) = self.slide.as_ref().map(|sl| (sl.from, sl.dir, sl.spring.value(now))) {
            // Both pages travel by page width + 40 px: the new one from the side we go to,
            // the one we left (drawn as it was) off to the other (Tor ui-design §5.2).
            let (from, dir, p) = sl;
            let dist = (panel.w + scale(40, dpi)) as f32;
            let now_at = (self.rail.selected, self.set_sub);
            (self.rail.selected, self.set_sub) = from;
            let mut old = self.paint_content(cx, panel, t, dialog_fade);
            (self.rail.selected, self.set_sub) = now_at;
            old.translate((-(dir as f32) * p * dist).round() as i32, 0);
            page.translate(((dir as f32) * (1.0 - p) * dist).round() as i32, 0);
            let clip = panel.inflate(-1);
            let mut both = Frame::default();
            both.append_clipped(old, clip);
            both.append_clipped(page, clip);
            page = both;
        }
        // The breadcrumb does not slide; it fades and rises with a rail page switch.
        let mut crumbs = Frame::default();
        self.paint_crumbs(&mut crumbs, panel, cx.dpi, t, cx.measure);
        page.append(crumbs);
        page.fade(appear);
        page.translate(0, slide);
        f.append(page);
        f.clip(None);
        // The page's search box, in the title bar (Tor ui-design §7.1).
        let search = self.title_search(cx);
        self.inbox.title_search = search.filter(|_| self.page() == Page::Notifications);
        self.find.field = search.filter(|_| self.page() == Page::Settings);
        self.find.dpi = dpi;
        if self.page() == Page::Notifications {
            let hover = match self.hover {
                Some(Hit::Inbox(i)) => Some(i),
                _ => None,
            };
            self.inbox.paint_title_search(&mut f, dpi, t, cx.measure, hover);
        }
        if self.find.field.is_some() {
            let hovered = self.hover == Some(Hit::Find);
            self.find.paint(&mut f, self.lang, hovered, t, dpi, cx.measure, now);
        }
        f
    }

    /// The labels of every settings page for "find a setting": each page laid out once,
    /// off-screen, at a fixed width with the data it has now.
    fn find_index(&mut self, dpi: u32, ms: &dyn Measure) -> Vec<find::Entry> {
        let panel = Rect::new(0, 0, scale(945, dpi), scale(700, dpi));
        let area = self.recv.area;
        let pages = SetSub::ALL
            .into_iter()
            .map(|sub| {
                let labels = self.page_labels(sub, panel, dpi, ms);
                (sub, labels.into_iter().map(|(t, _)| t).collect())
            })
            .collect();
        self.recv.area = area;
        find::assemble(self.lang, pages)
    }

    /// The labels a settings area draws at `panel` (content coordinates). Switches the
    /// receivers page to that area.
    fn page_labels(&mut self, sub: SetSub, panel: Rect, dpi: u32, ms: &dyn Measure) -> Vec<(String, Rect)> {
        if let Some(a) = area_of(sub) {
            self.recv.area = a;
        }
        // The protection page shows nothing but "loading" before its data comes: its rows are
        // the same for any data, so the defaults stand in.
        let stand_in = sub == SetSub::Guard && self.guard.data.is_none();
        if stand_in {
            self.guard.data = Some(Default::default());
        }
        let fp = fp_of(sub);
        let labels = crate::form::record_labels(|| {
            on_fp_ref!(self, fp, p, _w, _u, {
                let _ = p.build(panel, dpi, ms);
            })
        })
        .1;
        if stand_in {
            self.guard.data = None;
        }
        labels
    }

    /// Opens a result of "find a setting": its area, the query cleared, the setting scrolled
    /// to the middle of the view and highlighted (Tor ui-design §5.2).
    fn open_found(&mut self, e: &find::Entry, cx: &Cx) {
        self.find.clear();
        self.find.blur();
        if self.set_sub != e.sub {
            self.history.clear();
            self.open_settings(e.sub, cx.now);
        }
        let (panel, dpi, ms) = (self.panel(cx.w, cx.h, cx.dpi, cx.now), cx.dpi, cx.measure);
        let target = self
            .page_labels(e.sub, panel, dpi, ms)
            .into_iter()
            .find(|(t, _)| t.trim() == e.label)
            .map(|(_, r)| r);
        let fp = fp_of(e.sub);
        let now = cx.now;
        on_fp!(self, fp, p, _w, _u, {
            let (_, height) = p.build(panel, dpi, ms);
            let form = p.form_mut();
            match target {
                Some(r) => {
                    let vp = crate::form::viewport(panel, dpi);
                    form.scroll = r.y + r.h / 2 - (vp.y + vp.h / 2);
                    form.clamp_scroll(panel, dpi, height);
                    form.highlight = Some((r, now));
                }
                None => form.scroll = 0,
            }
        });
    }

    /// Where the current page's title-bar search box goes (above y = 0), if it has one and
    /// there is room: only the notification center searches.
    fn title_search(&self, cx: &Cx) -> Option<Rect> {
        if !matches!(self.page(), Page::Notifications | Page::Settings) {
            return None;
        }
        let dpi = cx.dpi;
        let title_end = scale(m::TITLE_X, dpi) + cx.measure.text_width(&self.title(), Font::WindowTitle);
        let r = m::title_search_rect(cx.w, title_end, dpi)?;
        Some(Rect::new(r.x, r.y - scale(m::TITLEBAR_H, dpi), r.w, r.h))
    }

    /// A title-bar control under (x, y) (y < 0): the search box, and on Settings the results
    /// panel hanging below it.
    pub fn titlebar_client(&self, x: i32, y: i32) -> bool {
        match self.page() {
            Page::Notifications => self.inbox.title_search.is_some_and(|r| r.contains(x, y)),
            Page::Settings => {
                self.find.field.is_some_and(|r| r.contains(x, y))
                    || self.find.panel_rect(self.find.dpi).is_some_and(|r| r.contains(x, y))
            }
            _ => false,
        }
    }

    /// The page's content (title, cards, dialog layer) as a frame, for the current page and
    /// settings area.
    fn paint_content(&mut self, cx: &Cx, panel: Rect, t: &Theme, dialog_fade: f32) -> Frame {
        let (dpi, now) = (cx.dpi, cx.now);
        let mut page = Frame::default();
        self.paint_page(&mut page, panel, dpi, t);
        if self.page() == Page::Notifications {
            let ih = |h: Option<Hit>| match h {
                Some(Hit::Inbox(i)) => Some(i),
                _ => None,
            };
            let (hover, pressed) = (ih(self.hover), ih(self.pressed));
            self.inbox
                .paint(&mut page, panel, dpi, t, cx.measure, hover, pressed, now);
            self.inbox.paint_tip(&mut page, panel, dpi, t, cx.measure, hover);
            self.inbox.paint_menu(&mut page, t, dpi, now);
        }
        if self.page() == Page::Forward {
            let fh = |h: Option<Hit>| match h {
                Some(Hit::Fwd(x)) => Some(x),
                _ => None,
            };
            let (hover, pressed) = (fh(self.hover), fh(self.pressed));
            self.fwd.paint(&mut page, panel, dpi, t, cx.measure, hover, pressed);
        }
        if let Some(fp) = self.fp() {
            let (hover, pressed, ms) = (self.hover, self.pressed, cx.measure);
            on_fp!(
                self,
                fp,
                p,
                _w,
                un,
                p.page_paint(&mut page, panel, dpi, t, ms, un(hover), un(pressed))
            );
        }
        // A dialog (scrim and box) fades in and the box rises (Tor ui-design §6.8).
        if let Some((mut scrim, mut body)) = page.take_overlay() {
            let rise = (self.dialog.offset(now) * scale(DIALOG_RISE, dpi) as f32).round() as i32;
            scrim.fade(dialog_fade);
            body.fade(dialog_fade);
            body.translate(0, rise);
            page.append(scrim);
            page.append(body);
        }
        page
    }

    /// The title as a breadcrumb trail (doc §7.4): upper names secondary and clickable,
    /// "›" between, the current page in the primary colour. Drawn apart from the content:
    /// it stays in place while a settings sub-page slides.
    fn paint_crumbs(&self, f: &mut Frame, panel: Rect, dpi: u32, t: &Theme, ms: &dyn Measure) {
        let crumbs = self.crumbs(panel, dpi, ms);
        for (i, (r, text, up)) in crumbs.iter().enumerate() {
            let hot = *up && self.hover == Some(Hit::Crumb(i as u8));
            let color = if !*up || hot { t.text_primary } else { t.text_secondary };
            let w = if *up { r.w } else { (panel.right() - r.x).max(r.w) };
            f.text(Rect::new(r.x, r.y, w, r.h), text, Font::Hero, color, Align::Left);
            if *up {
                f.text(
                    Rect::new(r.right() + scale(6, dpi), r.y, scale(24, dpi), r.h),
                    "›",
                    Font::Hero,
                    t.text_secondary,
                    Align::Left,
                );
            }
        }
    }

    fn paint_page(&self, f: &mut Frame, panel: Rect, dpi: u32, t: &Theme) {
        let l = self.lang;
        let x = panel.x + scale(m::CONTENT_LEFT_PAD, dpi);
        let cw = (panel.right() - x - scale(m::CONTENT_LEFT_PAD, dpi)).max(scale(200, dpi));
        let page = self.page();
        let y = scale(m::FIRST_CARD_Y, dpi);
        let pad = scale(m::CARD_PAD, dpi);
        let line = scale(22, dpi);

        if let Some((title, lines)) = page.planned(l) {
            let card = Rect::new(x, y, cw, scale(44, dpi) + line * lines.len() as i32 + scale(10, dpi));
            widgets::card(f, card, t, dpi);
            f.text(
                Rect::new(card.x + pad, card.y + scale(12, dpi), cw - 2 * pad, line),
                title,
                Font::CardTitle,
                t.text_primary,
                Align::Left,
            );
            for (i, s) in lines.iter().enumerate() {
                f.text(
                    Rect::new(
                        card.x + pad,
                        card.y + scale(40, dpi) + i as i32 * line,
                        cw - 2 * pad,
                        line,
                    ),
                    format!("•  {s}"),
                    Font::Body,
                    t.text_secondary,
                    Align::Left,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_fluent::frame::{ApproxMeasure, Op};
    use nlm_fluent::theme::Accent;
    use std::time::Duration;

    fn texts(f: &Frame) -> Vec<String> {
        f.ops
            .iter()
            .filter_map(|o| {
                if let Op::Text(t) = o {
                    Some(t.text.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    fn cx_at<'a>(m: &'a ApproxMeasure, now: Instant) -> Cx<'a> {
        Cx {
            shift: false,
            w: 1140,
            h: 860,
            dpi: 96,
            measure: m,
            now,
        }
    }

    /// The title text of a paint: (y, opacity).
    fn title_op(f: &Frame) -> (i32, f32) {
        f.ops
            .iter()
            .find_map(|o| match o {
                Op::Text(t) if t.font == Font::Hero => Some((t.rect.y, t.alpha)),
                _ => None,
            })
            .expect("a page title")
    }

    /// Tor ui-design §5.2: a page switch fades the new page in while it rises 20 px, over
    /// 220 ms with ease-in-out.
    #[test]
    fn page_switch_fades_in_and_rises_20px() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let theme = Theme::new(true, Accent::default());
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.go(1, t0);
        let rest = title_op(&cc.paint(&cx_at(&m, t0 + Duration::from_millis(400)), &theme, false));
        assert_eq!(rest.1, 1.0);
        let start = title_op(&cc.paint(&cx_at(&m, t0), &theme, false));
        assert_eq!(start.0 - rest.0, 20, "starts 20 px below");
        assert_eq!(start.1, 0.0);
        assert!(cc.animating(t0 + Duration::from_millis(100)));
        let mid = title_op(&cc.paint(&cx_at(&m, t0 + Duration::from_millis(110)), &theme, false));
        assert_eq!(mid.0 - rest.0, 10, "half way at half the time");
        assert!((mid.1 - 0.5).abs() < 0.01, "{}", mid.1);
        assert!(cc.page_in.done(t0 + Duration::from_millis(230)));
        assert!(!cc.animating(t0 + Duration::from_millis(1000)));
    }

    /// Tor ui-design §6.7, §7.1: the notification center's search box sits in the title bar
    /// (above y = 0), centred on the whole window; it takes the pointer there while the rest
    /// of the title bar stays a caption. Other pages show no search box.
    #[test]
    fn search_box_lives_in_the_title_bar() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let theme = Theme::new(true, Accent::default());
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.go(1, t0);
        let later = t0 + Duration::from_millis(500);
        let cx = cx_at(&m, later);
        let f = cc.paint(&cx, &theme, false);
        let r = cc.inbox.title_search.expect("a title-bar search box");
        assert!(r.bottom() <= 0, "above the content: {r:?}");
        assert!((r.x + r.w / 2 - 1140 / 2).abs() <= 1, "centred: {r:?}");
        assert_eq!(r.h, 26);
        let ph = f.ops.iter().find_map(|o| match o {
            Op::Text(t) if t.text == "搜尋通知" => Some(t.rect),
            _ => None,
        });
        assert!(ph.is_some_and(|p| p.y < 0), "{ph:?}");
        assert!(cc.titlebar_client(r.x + 10, r.y + 10));
        assert!(!cc.titlebar_client(r.x - 20, r.y + 10), "beside it: still a caption");
        assert!(cc.mouse_move(r.x + 10, r.y + 10, &cx));
        assert!(cc.text_cursor());
        assert!(cc.mouse_down(r.x + 10, r.y + 10, &cx));
        cc.key(&Key::Paste("RAID".into()), &cx);
        assert_eq!(cc.inbox.query().text.as_deref(), Some("RAID"));
        // Another page: none.
        cc.go(0, later);
        let _ = cc.paint(&cx_at(&m, later + Duration::from_millis(500)), &theme, false);
        assert!(!cc.titlebar_client(r.x + 10, r.y + 10));
    }

    /// "Find a setting" (Tor ui-design §5.2): the Settings page's title-bar box searches
    /// the labels of every settings page; a result opens its page with the row highlighted.
    #[test]
    fn find_a_setting_from_the_title_bar() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let theme = Theme::new(true, Accent::default());
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.show_settings(t0);
        let later = t0 + Duration::from_millis(500);
        let cx = cx_at(&m, later);
        let f = cc.paint(&cx, &theme, false);
        let r = cc.find.field.expect("a title-bar search box on Settings");
        assert!(r.bottom() <= 0, "{r:?}");
        assert!(f.ops.iter().any(|o| matches!(o, Op::Text(t) if t.text == "尋找設定")));
        assert!(cc.titlebar_client(r.x + 10, r.y + 10));
        assert!(cc.mouse_move(r.x + 10, r.y + 10, &cx));
        assert!(cc.text_cursor());
        cc.mouse_down(r.x + 10, r.y + 10, &cx);
        cc.mouse_up(r.x + 10, r.y + 10, &cx);
        assert!(cc.find.focus);
        // No index until something is typed.
        assert!(cc.find.index.is_none());
        cc.key(&Key::Paste("ntp".into()), &cx);
        {
            let idx = cc.find.index.as_ref().expect("built on the first query");
            let has = |label: &str, sub: SetSub| idx.iter().any(|e| e.label == label && e.sub == sub);
            assert!(has("時間服務（NTP）", SetSub::Ntp), "{idx:?}");
            assert!(has("剩餘時間校正", SetSub::Ups));
            assert!(has("防止放大攻擊", SetSub::Guard));
            assert!(has("語言", SetSub::Home));
        }
        assert!(!cc.find.hits().is_empty());
        // The panel hangs below the title bar and takes the clicks there.
        let _ = cc.paint(&cx, &theme, false);
        let panel = cc.find.panel_rect(96).expect("results panel");
        assert!(panel.y >= r.bottom());
        assert!(cc.titlebar_client(panel.x + 20, panel.y + 20) || panel.y + 20 >= 0);
        assert!(matches!(cc.hit(panel.x + 20, panel.y + 20, &cx), Some(Hit::FindRow(0))));
        // Clearing the query drops the index (rebuilt from the data next time).
        cc.key(&Key::Escape, &cx);
        assert!(cc.find.index.is_none() && cc.find.query().is_empty());
        // Enter opens the selected result: its page, the query cleared, the row highlighted
        // and scrolled into the middle of the view.
        cc.key(&Key::Paste("剩餘時間校正".into()), &cx);
        cc.key(&Key::Enter, &cx);
        assert_eq!(cc.page(), Page::Settings);
        assert_eq!(cc.set_sub, SetSub::Ups);
        assert!(cc.find.query().is_empty());
        let (rect, at) = cc.ups_set.form().highlight.expect("highlighted");
        assert_eq!(at, later);
        assert!(cc.animating(later + Duration::from_millis(1500)));
        let _ = rect;
        // A click on a result does the same (on release).
        cc.find.focus = true;
        cc.key(&Key::Paste("防止放大".into()), &cx);
        let _ = cc.paint(&cx, &theme, false);
        let panel = cc.find.panel_rect(96).expect("results panel");
        let (px, py) = (panel.x + 30, panel.y + 20);
        cc.mouse_down(px, py, &cx);
        assert_eq!(cc.set_sub, SetSub::Ups, "acts on release");
        cc.mouse_up(px, py, &cx);
        assert_eq!(cc.set_sub, SetSub::Guard);
        assert!(cc.guard.form().highlight.is_some());
        // Other pages have no settings search.
        cc.go(0, later);
        let _ = cc.paint(&cx_at(&m, later + Duration::from_millis(500)), &theme, false);
        assert!(cc.find.field.is_none());
    }

    /// (alpha of the darkest black rectangle, y of the dialog's shadow) of a paint.
    fn dialog_state(f: &Frame) -> (f32, Option<i32>) {
        let scrim = f
            .ops
            .iter()
            .filter_map(|o| match o {
                Op::Rect { color: 0, alpha, .. } => Some(*alpha),
                _ => None,
            })
            .fold(0.0f32, f32::max);
        let shadow = f.ops.iter().find_map(|o| match o {
            Op::Shadow { rect, .. } => Some(rect.y),
            _ => None,
        });
        (scrim, shadow)
    }

    /// Tor ui-design §6.8: a dialog fades in over 160 ms (scrim too) while rising 18 px on a
    /// critically damped spring; opening it again replays.
    #[test]
    fn dialog_fades_in_and_rises_each_time_it_opens() {
        use crate::receivers::{Dlg, RHit};
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let theme = Theme::new(true, Accent::default());
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.show_settings(t0);
        cc.open_settings(SetSub::Smtp, t0);
        let ms = |n: u64| Duration::from_millis(n);
        let t1 = t0 + ms(2000);
        let closed = cc.paint(&cx_at(&m, t1), &theme, false);
        assert_eq!(dialog_state(&closed).1, None);
        cc.recv.click(RHit::Edit(Dlg::Smtp));
        assert!(!cc.animating(t1) || cc.page_in.done(t1));
        let first = cc.paint(&cx_at(&m, t1), &theme, false);
        let (a0, y0) = dialog_state(&first);
        assert!(a0 < 0.01, "scrim starts clear: {a0}");
        assert!(cc.animating(t1 + ms(50)), "repaint timer keeps running");
        let mid = cc.paint(&cx_at(&m, t1 + ms(80)), &theme, false);
        let (am, ym) = dialog_state(&mid);
        let end = cc.paint(&cx_at(&m, t1 + ms(1500)), &theme, false);
        let (a1, y1) = dialog_state(&end);
        assert!((a1 - widgets::scrim_alpha(&theme)).abs() < 1e-6, "full scrim at rest");
        assert!(am > a0 && am < a1, "{a0} {am} {a1}");
        assert_eq!(y0.unwrap() - y1.unwrap(), 18, "starts 18 px below");
        let risen = y0.unwrap() - ym.unwrap();
        assert!(risen > 0 && risen < 18, "rising: {risen}");
        assert!(!cc.animating(t1 + ms(1500)));
        // Close and open again: it plays again.
        cc.recv.click(RHit::Cancel);
        let t2 = t1 + ms(3000);
        cc.paint(&cx_at(&m, t2), &theme, false);
        cc.recv.click(RHit::Edit(Dlg::Smtp));
        let again = cc.paint(&cx_at(&m, t2 + ms(1)), &theme, false);
        assert!(dialog_state(&again).0 < 0.01);
        assert_eq!(dialog_state(&again).1.unwrap() - y1.unwrap(), 18);
    }

    /// x of every text below the title (the page content) in a paint, sorted, no repeats.
    fn content_xs(f: &Frame) -> Vec<i32> {
        let mut v: Vec<i32> = f
            .ops
            .iter()
            .filter_map(|o| match o {
                // Right of the 220 px rail.
                Op::Text(t) if t.font != Font::Hero && t.rect.x >= 220 => Some(t.rect.x),
                _ => None,
            })
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// x of every page-title ("Hero") text in a paint.
    fn title_xs(f: &Frame) -> Vec<i32> {
        f.ops
            .iter()
            .filter_map(|o| match o {
                Op::Text(t) if t.font == Font::Hero => Some(t.rect.x),
                _ => None,
            })
            .collect()
    }

    /// Tor ui-design §5.2: going into a settings area slides the content in from the right
    /// (the old page leaves to the left) by page width + 40 on a critical spring; going back
    /// is the reverse; both pages are drawn while it runs.
    #[test]
    fn settings_subpages_slide_horizontally() {
        let t0 = Instant::now();
        let ms = |t: Instant, n: u64| t + Duration::from_millis(n);
        let m = ApproxMeasure { dpi: 96 };
        let theme = Theme::new(true, Accent::default());
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.show_settings(t0);
        let t1 = ms(t0, 3000);
        let rest = cc.paint(&cx_at(&m, t1), &theme, false);
        let home = content_xs(&rest);
        let home_title = title_xs(&rest);
        assert_eq!(home_title.len(), 1);
        let left = *home.iter().min().unwrap();
        let dist = 1140 - 220 + 40;
        // In: the area comes from the right, Home leaves to the left.
        cc.open_settings(SetSub::Smtp, t1);
        assert!(cc.animating(t1));
        let f = cc.paint(&cx_at(&m, t1), &theme, false);
        let start = content_xs(&f);
        assert!(start.contains(&left), "the old page is still where it was");
        assert!(
            start.iter().any(|x| *x >= left + dist - 1),
            "the new one a page + 40 px right: {start:?}"
        );
        // The breadcrumb is the new trail, already in place: it does not slide.
        let trail = title_xs(&f);
        assert_eq!(trail.len(), 3, "{trail:?}");
        let mid = cc.paint(&cx_at(&m, ms(t1, 120)), &theme, false);
        assert_eq!(title_xs(&mid), trail);
        let mid = content_xs(&mid);
        assert!(
            !mid.contains(&left),
            "the old page moved (left, off the panel): {mid:?}"
        );
        assert!(
            mid.iter().any(|x| *x > left && *x < left + dist),
            "the new one on its way: {mid:?}"
        );
        let t2 = ms(t1, 3000);
        assert!(!cc.animating(t2));
        let rest = cc.paint(&cx_at(&m, t2), &theme, false);
        assert_eq!(title_xs(&rest), trail);
        let area = content_xs(&rest);
        assert!(area.iter().all(|x| *x >= left && *x < left + dist), "{area:?}");
        // Back: the reverse; the trail is Home's at once.
        cc.back(t2);
        let f = cc.paint(&cx_at(&m, t2), &theme, false);
        let start = content_xs(&f);
        // Home starts off the panel to the left; the area is still where it was.
        assert_eq!(start, area);
        let mid = content_xs(&cc.paint(&cx_at(&m, ms(t2, 120)), &theme, false));
        assert_ne!(mid, area, "both on their way");
        assert_eq!(title_xs(&f), home_title);
        let t3 = ms(t2, 3000);
        assert_eq!(content_xs(&cc.paint(&cx_at(&m, t3), &theme, false)), home);
        // Switching rail pages slides nothing.
        cc.go(1, t3);
        let sw = title_xs(&cc.paint(&cx_at(&m, t3), &theme, false));
        assert_eq!(sw.len(), 1);
    }

    /// A link in a page's content (網路防護 → 前往設定) leads one level deeper: the content
    /// slides in from the right whether the target is another settings area or another rail
    /// page, and the breadcrumb is never faded out and redrawn; back slides the other way.
    #[test]
    fn links_slide_and_keep_the_breadcrumb() {
        let t0 = Instant::now();
        let ms = |t: Instant, n: u64| t + Duration::from_millis(n);
        let m = ApproxMeasure { dpi: 96 };
        let theme = Theme::new(true, Accent::default());
        let crumb_alpha = |f: &Frame| -> Vec<f32> {
            f.ops
                .iter()
                .filter_map(|op| match op {
                    Op::Text(t) if t.font == Font::Hero => Some(t.alpha),
                    _ => None,
                })
                .collect()
        };
        let net = PAGES.iter().position(|p| *p == Page::Network).unwrap();
        let settings = PAGES.iter().position(|p| *p == Page::Settings).unwrap();
        for (i, sub) in [(settings, SetSub::Smtp), (net, SetSub::Guard)] {
            let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
            cc.show_settings(t0);
            cc.open_settings(SetSub::Guard, t0);
            let t1 = ms(t0, 3000);
            let rest = cc.paint(&cx_at(&m, t1), &theme, false);
            let guard = content_xs(&rest);
            let left = *guard.iter().min().unwrap();
            cc.follow(i, sub, t1);
            let f = cc.paint(&cx_at(&m, ms(t1, 1)), &theme, false);
            assert!(crumb_alpha(&f).iter().all(|a| *a >= 1.0), "{:?}", crumb_alpha(&f));
            assert!(title_xs(&f).len() >= 2, "… 網路防護 › …: {:?}", title_xs(&f));
            let start = content_xs(&f);
            assert!(start.contains(&left), "the old page is still drawn: {start:?}");
            assert!(
                start.iter().any(|x| *x > left + 500),
                "the new one comes from the right"
            );
            let t2 = ms(t1, 3000);
            assert!(!cc.animating(t2));
            cc.paint(&cx_at(&m, t2), &theme, false);
            // Back: the reverse, the breadcrumb stays opaque too.
            cc.back(t2);
            let f = cc.paint(&cx_at(&m, ms(t2, 1)), &theme, false);
            assert!(crumb_alpha(&f).iter().all(|a| *a >= 1.0));
            assert!(cc.slide.as_ref().is_some_and(|s| s.dir == -1));
            assert_eq!(cc.page(), Page::Settings);
            assert_eq!(cc.set_sub, SetSub::Guard);
        }
    }

    /// The back arrow is "previous page": back along the links that were followed.
    #[test]
    fn back_returns_to_the_previous_page() {
        let t0 = Instant::now();
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.show_settings(t0);
        // Settings → Network protection → DHCP (both through links).
        cc.remember();
        cc.open_settings(SetSub::Guard, t0);
        cc.guard.form_mut().scroll = 240;
        cc.remember();
        cc.open_settings(SetSub::Senders, t0);
        cc.back(t0);
        assert_eq!((cc.page(), cc.set_sub), (Page::Settings, SetSub::Guard));
        assert_eq!(cc.guard.form().scroll, 240, "where it was scrolled to");
        // Network protection → the direct-network page, and back.
        cc.remember();
        let net = PAGES.iter().position(|p| *p == Page::Network).unwrap();
        cc.go(net, t0);
        let panel = Rect::new(200, 0, 900, 800);
        let m = ApproxMeasure { dpi: 96 };
        assert_eq!(cc.crumbs(panel, 96, &m).len(), 2, "a trail on a page reached by a link");
        cc.back(t0);
        assert_eq!((cc.page(), cc.set_sub), (Page::Settings, SetSub::Guard));
        cc.back(t0);
        assert_eq!((cc.page(), cc.set_sub), (Page::Settings, SetSub::Home));
        // Without history a settings area goes up a level; the rail starts over.
        cc.open_settings(SetSub::Smtp, t0);
        cc.back(t0);
        assert_eq!(cc.set_sub, SetSub::Home);
        cc.remember();
        cc.go(net, t0);
        cc.show_settings(t0);
        assert!(cc.history.is_empty());
    }

    /// Doc §7.4: no back arrow; "page › middle › current", at most three levels, the upper
    /// names clickable.
    #[test]
    fn breadcrumbs_replace_the_back_arrow() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(220, 0, 900, 800);
        let labels = |cc: &ControlCenter| {
            cc.crumbs(panel, 96, &m)
                .into_iter()
                .map(|(_, t, up)| (t, up))
                .collect::<Vec<_>>()
        };
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.show_settings(t0);
        assert_eq!(labels(&cc), vec![("設定".to_string(), false)], "a plain title");
        cc.remember();
        cc.open_settings(SetSub::Guard, t0);
        assert_eq!(
            labels(&cc),
            vec![
                ("設定".to_string(), true),
                (SetSub::Guard.title(Lang::Zh).to_string(), false)
            ]
        );
        // Guard → Senders through a link: three levels; the middle one goes back to Guard.
        cc.remember();
        cc.open_settings(SetSub::Senders, t0);
        let cr = cc.crumbs(panel, 96, &m);
        assert_eq!(cr.len(), 3);
        assert_eq!(cr[1].1, SetSub::Guard.title(Lang::Zh));
        assert!(
            cr[0].0.right() < cr[1].0.x && cr[1].0.right() < cr[2].0.x,
            "left to right"
        );
        let mid = cr[1].0;
        let cx = Cx {
            shift: false,
            w: 1140,
            h: 860,
            dpi: 96,
            measure: &m,
            now: t0,
        };
        assert_eq!(cc.hit(mid.x + 4, mid.y + 8, &cx), Some(Hit::Crumb(1)));
        assert_eq!(
            cc.hit(cr[2].0.x + 4, cr[2].0.y + 8, &cx),
            None,
            "the current page is not a link"
        );
        cc.crumb(1, t0);
        assert_eq!(cc.set_sub, SetSub::Guard);
        // The first level goes all the way up and forgets the trail.
        cc.crumb(0, t0);
        assert_eq!((cc.page(), cc.set_sub), (Page::Settings, SetSub::Home));
        assert!(cc.history.is_empty());
        // A page reached through a link: "previous › current".
        cc.remember();
        cc.open_settings(SetSub::Guard, t0);
        cc.remember();
        let net = PAGES.iter().position(|p| *p == Page::Network).unwrap();
        cc.go(net, t0);
        assert_eq!(
            labels(&cc),
            vec![
                (SetSub::Guard.title(Lang::Zh).to_string(), true),
                (Page::Network.label(Lang::Zh).to_string(), false)
            ]
        );
        cc.crumb(0, t0);
        assert_eq!((cc.page(), cc.set_sub), (Page::Settings, SetSub::Guard));
    }

    #[test]
    fn navigation_switches_page_on_release() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let cx = Cx {
            shift: false,
            w: 1140,
            h: 860,
            dpi: 96,
            measure: &m,
            now: t0,
        };
        let mut cc = ControlCenter::new(
            Lang::Zh,
            ServiceView {
                connected: true,
                unread: 3,
                ..Default::default()
            },
            0,
        );
        cc.take_commands();
        let item1_y = 48 + 44 + 10;
        assert!(cc.mouse_down(60, item1_y, &cx));
        // Released elsewhere: nothing happens.
        cc.mouse_up(60, 400, &cx);
        assert_eq!(cc.page(), Page::Overview);
        cc.mouse_down(60, item1_y, &cx);
        cc.mouse_up(60, item1_y, &cx);
        assert_eq!(cc.page(), Page::Notifications);
        assert!(matches!(cc.take_commands().as_slice(), [UiCommand::Load(_)]));
        assert!(cc.animating(t0 + Duration::from_millis(50)));
        assert!(
            !cc.animating(t0 + Duration::from_millis(1000)),
            "the indicator spring has settled"
        );
    }

    #[test]
    fn overview_shows_service_state() {
        let t0 = Instant::now();
        let theme = Theme::new(true, Accent::default());
        let m = ApproxMeasure { dpi: 96 };
        let cx = Cx {
            shift: false,
            w: 1140,
            h: 860,
            dpi: 96,
            measure: &m,
            now: t0,
        };
        let mut cc = ControlCenter::new(
            Lang::Zh,
            ServiceView {
                connected: true,
                unread: 3,
                ..Default::default()
            },
            0,
        );
        let f = cc.paint(&cx, &theme, true);
        assert!(texts(&f).iter().any(|s| s == "服務執行中"));
        assert!(texts(&f).iter().any(|s| s == "3"), "unread count");
        let mut cc = ControlCenter::new(Lang::En, ServiceView::default(), 0);
        let f = cc.paint(&cx, &theme, false);
        assert!(texts(&f).iter().any(|s| s.contains("not reachable")));
    }

    #[test]
    fn rail_toggle_collapses() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let cx = Cx {
            shift: false,
            w: 1140,
            h: 860,
            dpi: 96,
            measure: &m,
            now: t0,
        };
        let mut cc = ControlCenter::new(Lang::En, ServiceView::default(), 0);
        cc.mouse_down(20, 10, &cx);
        cc.mouse_up(20, 10, &cx);
        let theme = Theme::new(false, Accent::default());
        let later = Cx {
            now: t0 + Duration::from_millis(500),
            ..cx
        };
        let f = cc.paint(&later, &theme, false);
        // Collapsed rail: no item labels, page title still drawn.
        assert!(!texts(&f).contains(&"Settings".to_string()));
        assert!(texts(&f).contains(&"Overview".to_string()));
    }

    #[test]
    fn inbox_page_is_wired() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let cx = Cx {
            shift: false,
            w: 1140,
            h: 860,
            dpi: 96,
            measure: &m,
            now: t0,
        };
        let mut cc = ControlCenter::new(Lang::En, ServiceView::default(), 0);
        cc.mouse_down(60, 48 + 44 + 10, &cx);
        cc.mouse_up(60, 48 + 44 + 10, &cx);
        cc.apply(UiEvent::Inbox(vec![]));
        let theme = Theme::new(true, Accent::default());
        let f = cc.paint(
            &Cx {
                now: t0 + Duration::from_millis(300),
                ..cx
            },
            &theme,
            true,
        );
        assert!(texts(&f).contains(&"No notifications".to_string()));
        assert!(texts(&f).contains(&"Bulk actions".to_string()));
    }

    #[test]
    fn built_pages_have_no_placeholder() {
        for l in [Lang::Zh, Lang::En] {
            assert!(Page::Notifications.planned(l).is_none());
            assert!(Page::Overview.planned(l).is_none());
        }
    }

    #[test]
    fn settings_page_loads_and_sends() {
        let t0 = Instant::now();
        let m = ApproxMeasure { dpi: 96 };
        let cx = Cx {
            shift: false,
            w: 1140,
            h: 860,
            dpi: 96,
            measure: &m,
            now: t0,
        };
        let mut cc = ControlCenter::new(Lang::Zh, ServiceView::default(), 0);
        cc.take_commands();
        let settings = PAGES.iter().position(|p| *p == Page::Settings).unwrap() as i32;
        let y = 48 + 44 * settings + 10;
        cc.mouse_down(60, y, &cx);
        cc.mouse_up(60, y, &cx);
        assert_eq!(cc.page(), Page::Settings);
        // The first level lists the areas; the receivers open from their card.
        assert_eq!(cc.set_sub, SetSub::Home);
        cc.mouse_down(400, 318, &cx);
        cc.mouse_up(400, 318, &cx);
        assert_eq!(cc.set_sub, SetSub::Senders);
        assert_eq!(
            cc.take_commands(),
            vec![UiCommand::LoadRetention, UiCommand::LoadReceivers]
        );
        // The service comes up later: the page asks again because nothing was loaded.
        assert!(cc.set_service(ServiceView {
            connected: true,
            ..Default::default()
        }));
        assert_eq!(
            cc.take_commands(),
            vec![UiCommand::LoadRetention, UiCommand::LoadReceivers]
        );
        cc.apply(UiEvent::Retention(nlm_core::config::RetentionPolicy::default()));
        // Back to the list, then the retention area.
        cc.open_settings(SetSub::Retention, t0);
        let theme = Theme::new(true, Accent::default());
        let f = cc.paint(&cx, &theme, true);
        let t = texts(&f);
        assert!(t.iter().any(|s| s.contains("7 天")), "{t:?}");
        assert!(t.iter().any(|s| s.contains("50,000")));
        assert!(t.iter().any(|s| s.contains("通知保留")), "breadcrumb");
        assert!(!t.iter().any(|s| s.contains("規劃中")));
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;
    use nlm_fluent::canvas::Canvas;
    use nlm_fluent::frame::{draw_shape, ApproxMeasure, Op};
    use nlm_fluent::theme::Accent;
    use std::time::Duration;

    /// Rasterizes every page (shapes only; text is GDI) at several DPIs and both themes, so
    /// panics in drawing code show up in tests rather than in the running app.
    #[test]
    fn every_page_rasterizes() {
        for dpi in [96u32, 144] {
            for dark in [true, false] {
                for connected in [false, true] {
                    let m = ApproxMeasure { dpi };
                    let (w, h) = (scale(1140, dpi), scale(860, dpi));
                    let t0 = Instant::now();
                    let cx = Cx {
                        shift: false,
                        w,
                        h,
                        dpi,
                        measure: &m,
                        now: t0,
                    };
                    let view = ServiceView {
                        connected,
                        inbox: 3,
                        unread: 1,
                        archived: 2,
                    };
                    let mut cc = ControlCenter::new(Lang::Zh, view, 0);
                    cc.apply(UiEvent::Retention(nlm_core::config::RetentionPolicy::default()));
                    let theme = Theme::new(dark, Accent::default());
                    for i in 0..PAGES.len() as i32 {
                        let y = scale(48 + 44 * i + 10, dpi);
                        cc.mouse_down(scale(60, dpi), y, &cx);
                        cc.mouse_up(scale(60, dpi), y, &cx);
                        for ms in [30u64, 400] {
                            let c = Cx {
                                now: t0 + Duration::from_millis(ms),
                                ..cx
                            };
                            let f = cc.paint(&c, &theme, dark);
                            let mut px = vec![0u32; (w * h) as usize];
                            let mut canvas = Canvas::new(w, h, &mut px);
                            for op in &f.ops {
                                if !matches!(op, Op::Text(_)) {
                                    draw_shape(&mut canvas, op);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
