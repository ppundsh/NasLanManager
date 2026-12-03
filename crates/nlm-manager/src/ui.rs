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
use crate::text::{tr, Lang};
use crate::ups::{UpsField, UpsHit, UpsPage};
use nlm_fluent::anim::Tween;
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
    /// The back button next to a settings area's title.
    Back,
    /// The "設定" in the title of a settings area.
    Crumb,
}

pub struct ControlCenter {
    lang: Lang,
    rail: NavRail,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    /// Page switch slide-in (doc §11: 200 ms, from 14 px below).
    page_in: Tween,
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
            page_in: Tween::settled(1.0),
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
            UiEvent::Guard(_) => self.guard.apply(ev),
            UiEvent::Nas(_) | UiEvent::NasStatus(_) | UiEvent::NasTested(_) => {
                self.nas_set.apply(ev.clone());
                self.nas.apply(ev);
            }
            UiEvent::Updates(_) | UiEvent::UpdateChecked(_) | UiEvent::UpdateInstalled(_) => self.about.apply(ev),
            UiEvent::SmtpStatus(_) | UiEvent::SyslogStatus(_) | UiEvent::SnmpStatus(_) | UiEvent::WebhookStatus(_) => {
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
            Page::Settings => match self.set_sub {
                SetSub::Home => Some(Fp::Home),
                SetSub::Nas => Some(Fp::NasSet),
                SetSub::Guard => Some(Fp::Guard),
                SetSub::Ups => Some(Fp::UpsSet),
                SetSub::Senders
                | SetSub::Smtp
                | SetSub::Syslog
                | SetSub::Snmp
                | SetSub::Webhook
                | SetSub::Retention => Some(Fp::Recv),
            },
            _ => None,
        }
    }

    /// The back button left of a settings area's title.
    /// The "設定" of the "設定 › area" title: clicking it goes back like the arrow.
    fn crumb_rect(&self, panel: Rect, dpi: u32) -> Option<Rect> {
        if !self.in_settings_area() {
            return None;
        }
        self.back_rect(panel, dpi).map(|b| {
            let hw = (self.page().label(self.lang).chars().count() as i32) * scale(26, dpi);
            Rect::new(b.right() + scale(4, dpi), b.y, hw + scale(8, dpi), b.h)
        })
    }

    fn in_settings_area(&self) -> bool {
        self.page() == Page::Settings && self.set_sub != SetSub::Home
    }

    /// Shown in a settings area, and on any page reached through an in-page link.
    fn back_rect(&self, panel: Rect, dpi: u32) -> Option<Rect> {
        (self.in_settings_area() || !self.history.is_empty()).then(|| {
            Rect::new(
                panel.x + scale(m::CONTENT_LEFT_PAD, dpi) - scale(6, dpi),
                scale(m::PAGE_TITLE_Y, dpi) - scale(4, dpi),
                scale(36, dpi),
                scale(32, dpi),
            )
        })
    }

    /// Opens an area of the Settings page.
    fn open_settings(&mut self, sub: SetSub, now: Instant) {
        self.set_sub = sub;
        self.page_in = Tween::start(0.0, 1.0, 200, now);
        self.recv.page_blur();
        self.nas_set.page_blur();
        self.guard.page_blur();
        self.ups_set.page_blur();
        match sub {
            SetSub::Home => {}
            SetSub::Senders | SetSub::Smtp | SetSub::Syslog | SetSub::Snmp | SetSub::Webhook | SetSub::Retention => {
                self.recv.area = match sub {
                    SetSub::Senders => Area::Senders,
                    SetSub::Smtp => Area::Smtp,
                    SetSub::Syslog => Area::Syslog,
                    SetSub::Snmp => Area::Snmp,
                    SetSub::Webhook => Area::Webhook,
                    _ => Area::Retention,
                };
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
            .is_some_and(|fp| on_fp_ref!(self, fp, p, _w, _u, p.form().gliding));
        self.rail.animating(now) || !self.page_in.done(now) || self.inbox.animating(now) || glide
    }

    fn hit(&self, x: i32, y: i32, cx: &Cx) -> Option<Hit> {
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
            if self.back_rect(panel, cx.dpi).is_some_and(|r| r.contains(x, y)) {
                return Some(Hit::Back);
            }
            if self.crumb_rect(panel, cx.dpi).is_some_and(|r| r.contains(x, y)) {
                return Some(Hit::Crumb);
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
        let mut dirty = self.pressed.is_some();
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

    pub fn key(&mut self, k: &Key, _cx: &Cx) -> KeyReply {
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
        let c = self.inbox.blur() | self.inbox.close_menu();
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
                            self.remember();
                            self.open_settings(sub, cx.now);
                        }
                        Some(GuardTarget::Network) => {
                            if let Some(i) = PAGES.iter().position(|p| *p == Page::Network) {
                                self.remember();
                                self.go(i, cx.now);
                            }
                        }
                        None => {}
                    }
                }
                Hit::UpsSet(h) => self.ups_set.page_up(h),
                Hit::Home(h) => {
                    self.home.page_up(h);
                    if let Some(sub) = self.home.goto.take() {
                        self.remember();
                        self.open_settings(sub, cx.now);
                    }
                }
                Hit::Back => self.back(cx.now),
                Hit::Crumb => {
                    self.history.clear();
                    self.open_settings(SetSub::Home, cx.now);
                }
                Hit::Over(h) => {
                    self.over.page_up(h);
                    if let Some(p) = self.over.goto.take() {
                        if let Some(i) = PAGES.iter().position(|x| *x == p) {
                            self.remember();
                            self.go(i, cx.now);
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
        if i != self.rail.selected {
            self.go(i, now);
        }
        if PAGES[i] == Page::Settings {
            self.open_settings(sub, now);
        }
        if let Some(fp) = self.fp() {
            on_fp!(self, fp, p, _w, _u, p.form_mut().scroll = scroll);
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
        self.inbox.close_menu();
        self.net.page_blur();
        self.recv.page_blur();
        self.fwd.blur();
        self.ups.page_blur();
        self.nas.page_blur();
        self.about.page_blur();
        self.over.page_blur();
        self.rail.select(i, now);
        self.page_in = Tween::start(0.0, 1.0, 200, now);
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
        self.rail.paint(&mut f, t, dpi, now, rail_hover, rail_pressed);
        // A dialog dims the whole window: the page does its part, this the rail and the
        // title bar (above y = 0 once the host moves the frame under its title).
        if self.modal_open(panel, dpi, cx.measure) {
            let a = nlm_fluent::widgets::scrim_alpha(t);
            let up = scale(80, dpi);
            f.rect(Rect::new(0, -up, panel.x, cx.h + up), 0x000000, a);
            f.rect(Rect::new(panel.x, -up, panel.w, up), 0x000000, a);
        }

        // Page content, sliding in after a page switch.
        let slide = ((1.0 - self.page_in.value(now)) * scale(14, dpi) as f32).round() as i32;
        f.clip(Some(panel.inflate(-1)));
        let mut page = Frame::default();
        self.paint_page(&mut page, panel, dpi, t);
        if self.page() == Page::Notifications {
            let ih = |h: Option<Hit>| match h {
                Some(Hit::Inbox(i)) => Some(i),
                _ => None,
            };
            let (hover, pressed) = (ih(self.hover), ih(self.pressed));
            self.inbox.paint(&mut page, panel, dpi, t, cx.measure, hover, pressed);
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
        page.translate(0, slide);
        f.append(page);
        f.clip(None);
        f
    }

    fn paint_page(&self, f: &mut Frame, panel: Rect, dpi: u32, t: &Theme) {
        let l = self.lang;
        let x = panel.x + scale(m::CONTENT_LEFT_PAD, dpi);
        let cw = (panel.right() - x - scale(m::CONTENT_LEFT_PAD, dpi)).max(scale(200, dpi));
        let page = self.page();
        match self.back_rect(panel, dpi) {
            // A settings area: back button, then "設定 › area".
            Some(b) => {
                if self.hover == Some(Hit::Back) {
                    f.round_rect(b, scale(6, dpi) as f32, t.btn_hover_bg, 1.0, None);
                }
                f.glyph(b, '\u{E72B}', 12, t.text_primary);
                let tx = b.right() + scale(8, dpi);
                if !self.in_settings_area() {
                    // A page reached through a link: the arrow, then its plain title.
                    f.text(
                        Rect::new(tx, scale(m::PAGE_TITLE_Y, dpi) - scale(6, dpi), cw, scale(36, dpi)),
                        page.label(l),
                        Font::Hero,
                        t.text_primary,
                        Align::Left,
                    );
                } else {
                    let home = page.label(l);
                    let hw = (home.chars().count() as i32) * scale(26, dpi);
                    if let Some(c) = self.crumb_rect(panel, dpi) {
                        let a = match (self.hover == Some(Hit::Crumb), self.pressed == Some(Hit::Crumb)) {
                            (_, true) => 0.45,
                            (true, _) => 1.0,
                            _ => 0.0,
                        };
                        if a > 0.0 {
                            f.round_rect(c, scale(6, dpi) as f32, t.btn_hover_bg, a, None);
                        }
                    }
                    f.text(
                        Rect::new(tx, scale(m::PAGE_TITLE_Y, dpi) - scale(6, dpi), hw, scale(36, dpi)),
                        home,
                        Font::Hero,
                        if self.hover == Some(Hit::Crumb) {
                            t.text_primary
                        } else {
                            t.text_secondary
                        },
                        Align::Left,
                    );
                    f.text(
                        Rect::new(tx + hw, scale(m::PAGE_TITLE_Y, dpi) - scale(6, dpi), cw, scale(36, dpi)),
                        format!("›  {}", self.set_sub.title(l)),
                        Font::Hero,
                        t.text_primary,
                        Align::Left,
                    );
                }
            }
            None => f.text(
                Rect::new(x, scale(m::PAGE_TITLE_Y, dpi) - scale(6, dpi), cw, scale(36, dpi)),
                page.label(l),
                Font::Hero,
                t.text_primary,
                Align::Left,
            ),
        }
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
        assert!(cc.back_rect(panel, 96).is_some(), "arrow on a page reached by a link");
        assert!(cc.crumb_rect(panel, 96).is_none());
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
        assert!(!cc.animating(t0 + Duration::from_millis(400)));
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
