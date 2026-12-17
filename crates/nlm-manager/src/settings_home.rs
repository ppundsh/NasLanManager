//! The Settings page's first level (Windows 11 settings): one card per area with an icon, a
//! title, a summary and a chevron; a click opens that area's page (with a back button and
//! "設定 › …" in the title). The "一般" group on top holds the control center's own settings
//! in place (language menu, start-at-sign-in switch), as Windows does for single settings.

use crate::form::{El, Form, FormPage, Tone, CHEVRON_RIGHT};
use crate::prefs::{self, Prefs};
use crate::text::{tr, Lang};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::Rect;

/// The areas of the Settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetSub {
    Home,
    Senders,
    Smtp,
    Syslog,
    Snmp,
    Webhook,
    Retention,
    Nas,
    Ups,
    Guard,
    /// The time server (NTP).
    Ntp,
}

impl SetSub {
    /// Every area, in the order of the Settings page.
    pub const ALL: [SetSub; 11] = [
        SetSub::Home,
        SetSub::Senders,
        SetSub::Smtp,
        SetSub::Syslog,
        SetSub::Snmp,
        SetSub::Webhook,
        SetSub::Retention,
        SetSub::Nas,
        SetSub::Ups,
        SetSub::Ntp,
        SetSub::Guard,
    ];

    /// The group the area is listed under on the Settings page.
    pub fn group(self, l: Lang) -> &'static str {
        match self {
            SetSub::Home => tr(l, "一般", "General"),
            SetSub::Senders | SetSub::Smtp | SetSub::Syslog | SetSub::Snmp | SetSub::Webhook => {
                tr(l, "通知接收", "Receiving notifications")
            }
            SetSub::Retention => tr(l, "通知中心", "Notification center"),
            SetSub::Nas | SetSub::Ups | SetSub::Ntp => tr(l, "裝置", "Devices"),
            SetSub::Guard => tr(l, "安全", "Security"),
        }
    }

    pub fn title(self, l: Lang) -> &'static str {
        match self {
            SetSub::Home => tr(l, "設定", "Settings"),
            SetSub::Senders => tr(l, "允許的傳送者", "Allowed senders"),
            SetSub::Smtp => tr(l, "電子郵件（SMTP）", "E-mail (SMTP)"),
            SetSub::Syslog => "Syslog",
            SetSub::Snmp => "SNMP Trap",
            SetSub::Webhook => "Webhook",
            SetSub::Retention => tr(l, "通知保留", "Retention"),
            SetSub::Nas => tr(l, "NAS 連線", "NAS connection"),
            SetSub::Ups => tr(l, "UPS 與自動關機", "UPS and shutdown"),
            SetSub::Guard => tr(l, "網路防護", "Network protection"),
            SetSub::Ntp => tr(l, "時間服務（NTP）", "Time server (NTP)"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HomeField {}

/// What the Settings home reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeHit {
    Open(SetSub),
    /// Open / close the language menu.
    LangMenu,
    Lang(usize),
    Autostart,
}

pub struct SettingsHome {
    lang: Lang,
    form: Form<HomeField>,
    pub prefs: Prefs,
    lang_menu: bool,
    /// Preferences changed: (new ones, the language changed: rebuild the window in it).
    pub changed: Option<(Prefs, bool)>,
    /// The area chosen by a click (the control center switches to it).
    pub goto: Option<SetSub>,
    /// One-line state shown under an area's title instead of its description.
    pub summary: std::collections::HashMap<SetSub, (String, Tone)>,
}

impl SettingsHome {
    pub fn new(lang: Lang) -> Self {
        Self {
            lang,
            form: Form::default(),
            prefs: Prefs::default(),
            lang_menu: false,
            changed: None,
            goto: None,
            summary: Default::default(),
        }
    }
}

impl FormPage for SettingsHome {
    type H = HomeHit;
    type F = HomeField;

    fn form(&self) -> &Form<HomeField> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<HomeField> {
        &mut self.form
    }

    fn order(&self) -> Vec<HomeField> {
        Vec::new()
    }

    fn close_menus(&mut self) {
        self.lang_menu = false;
    }

    fn click(&mut self, h: HomeHit) {
        match h {
            HomeHit::Open(sub) => self.goto = Some(sub),
            HomeHit::LangMenu => self.lang_menu = !self.lang_menu,
            HomeHit::Lang(i) => {
                self.lang_menu = false;
                let choice = prefs::CHOICES[i];
                if choice != self.prefs.language {
                    self.prefs.language = choice;
                    self.changed = Some((self.prefs, true));
                }
            }
            HomeHit::Autostart => {
                self.prefs.autostart = !self.prefs.autostart;
                self.changed = Some((self.prefs, false));
            }
        }
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<HomeHit, HomeField>>, i32) {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        // ---- 一般: settings changed in place.
        v.push(El::Text(
            Rect::new(x, y, cw, s(22)),
            tr(l, "一般", "General").into(),
            Font::CardTitle,
            Tone::Primary,
        ));
        y += s(30);
        let mut menu = None;
        let general: [(char, &str, &str); 2] = [
            (
                '\u{F2B7}',
                tr(l, "語言", "Language"),
                tr(
                    l,
                    "控制中心與系統匣的顯示語言，選擇後立即套用",
                    "For the control center and the tray; applies at once",
                ),
            ),
            (
                '\u{E7E8}',
                tr(l, "登入時啟動控制中心", "Start the control center at sign-in"),
                tr(
                    l,
                    "在系統匣顯示狀態與通知；背景服務不受影響，一律隨開機執行",
                    "Shows status and notifications in the tray; the service always starts with Windows",
                ),
            ),
        ];
        for (i, (icon, title, desc)) in general.into_iter().enumerate() {
            let r = Rect::new(x, y, cw, s(m::NAV_CARD_H));
            v.push(El::Card(r));
            v.push(El::Glyph(
                Rect::new(x + s(28) - s(12), y + s(20), s(24), s(24)),
                icon,
                20,
                Tone::Primary,
            ));
            let title_r = Rect::new(x + s(56), y + s(12), cw - s(320), s(22));
            crate::form::label(title, title_r);
            v.push(El::Text(title_r, title.into(), Font::Body, Tone::Primary));
            v.push(El::Text(
                Rect::new(x + s(56), y + s(33), cw - s(320), s(20)),
                desc.into(),
                Font::Caption,
                Tone::Secondary,
            ));
            if i == 0 {
                let label = prefs::choice_label(self.prefs.language, l);
                let tw = nlm_fluent::flyout::trigger_width(&label, dpi, ms).max(s(180));
                let trig = Rect::new(x + cw - s(30) - tw, y + s(18), tw, s(28));
                v.push(El::Trigger(trig, HomeHit::LangMenu, label, self.lang_menu));
                if self.lang_menu {
                    let sel = prefs::CHOICES
                        .iter()
                        .position(|c| *c == self.prefs.language)
                        .unwrap_or(0);
                    let fl = nlm_fluent::flyout::Flyout::open(
                        trig,
                        prefs::CHOICES.iter().map(|c| prefs::choice_label(*c, l)).collect(),
                        sel,
                        Rect::new(panel.x, 0, panel.w, i32::MAX / 4),
                        dpi,
                        ms,
                        std::time::Instant::now(),
                    );
                    menu = Some(El::Menu(
                        Box::new(fl),
                        (0..prefs::CHOICES.len()).map(HomeHit::Lang).collect(),
                    ));
                }
            } else {
                let on = self.prefs.autostart;
                v.push(El::Text(
                    Rect::new(x + cw - s(30) - s(40) - s(70), y + s(22), s(60), s(20)),
                    if on {
                        tr(l, "開啟", "On")
                    } else {
                        tr(l, "關閉", "Off")
                    }
                    .into(),
                    Font::Body,
                    Tone::Primary,
                ));
                v.push(El::Toggle(
                    Rect::new(x + cw - s(30) - s(40), y + s(22), s(40), s(20)),
                    HomeHit::Autostart,
                    on,
                    true,
                ));
            }
            y = r.bottom() + s(m::NAV_CARD_GAP);
        }
        y += s(14);
        // (area, icon, description, group title before it)
        let rows: [(SetSub, char, &str, Option<&str>); 10] = [
            (
                SetSub::Senders,
                '\u{E72E}',
                tr(l, "只接受哪些裝置送來的通知", "Which devices may send notifications"),
                Some(tr(l, "通知接收", "Receiving notifications")),
            ),
            (
                SetSub::Smtp,
                '\u{E715}',
                tr(l, "NAS 寄來的通知郵件", "Notification mail from the NAS"),
                None,
            ),
            (
                SetSub::Syslog,
                '\u{E9D9}',
                tr(l, "NAS 的系統記錄", "System logs from the NAS"),
                None,
            ),
            (
                SetSub::Snmp,
                '\u{E968}',
                tr(l, "SNMP Trap（v1／v2c／v3）", "SNMP traps (v1 / v2c / v3)"),
                None,
            ),
            (
                SetSub::Webhook,
                '\u{E71B}',
                tr(l, "JSON、ntfy、Gotify 相容端點", "JSON, ntfy and Gotify endpoints"),
                None,
            ),
            (
                SetSub::Retention,
                '\u{E81C}',
                tr(l, "自動封存、刪除與數量上限", "Archive, delete and limit"),
                Some(tr(l, "通知中心", "Notification center")),
            ),
            (
                SetSub::Nas,
                '\u{EDA2}',
                tr(
                    l,
                    "QTS 位址、帳號、讀取間隔、通知門檻",
                    "QTS address, account, interval, thresholds",
                ),
                Some(tr(l, "裝置", "Devices")),
            ),
            (
                SetSub::Ups,
                '\u{E83F}',
                tr(
                    l,
                    "NUT 伺服器、帳號、低電量自動關機",
                    "NUT server, account, shutdown on low battery",
                ),
                None,
            ),
            (
                SetSub::Ntp,
                '\u{E823}',
                tr(l, "讓 NAS 向這台電腦對時", "The NAS sets its clock from this PC"),
                None,
            ),
            (
                SetSub::Guard,
                '\u{EA18}',
                tr(
                    l,
                    "DHCP、ARP、來源驗證、速率限制與各協定的防護",
                    "DHCP, ARP, source checks, rate limits and every protocol's protection",
                ),
                Some(tr(l, "安全", "Security")),
            ),
        ];
        for (sub, icon, desc, group) in rows {
            if let Some(g) = group {
                if y > s(m::FIRST_CARD_Y) {
                    y += s(14);
                }
                v.push(El::Text(
                    Rect::new(x, y, cw, s(22)),
                    g.into(),
                    Font::CardTitle,
                    Tone::Primary,
                ));
                y += s(30);
            }
            let r = Rect::new(x, y, cw, s(m::NAV_CARD_H));
            v.push(El::Card(r));
            v.push(El::Row(r, HomeHit::Open(sub), true));
            v.push(El::Glyph(
                Rect::new(x + s(28) - s(12), y + s(20), s(24), s(24)),
                icon,
                20,
                Tone::Primary,
            ));
            let title_r = Rect::new(x + s(56), y + s(12), cw - s(120), s(22));
            crate::form::label(sub.title(l), title_r);
            v.push(El::Text(title_r, sub.title(l).into(), Font::Body, Tone::Primary));
            let (summary, tone) = self
                .summary
                .get(&sub)
                .cloned()
                .unwrap_or_else(|| (desc.to_string(), Tone::Secondary));
            v.push(El::Text(
                Rect::new(x + s(56), y + s(33), cw - s(120), s(20)),
                summary,
                Font::Caption,
                tone,
            ));
            v.push(El::Glyph(
                Rect::new(x + cw - s(24) - s(11), y + s(21), s(22), s(22)),
                CHEVRON_RIGHT,
                10,
                Tone::Secondary,
            ));
            y = r.bottom() + s(m::NAV_CARD_GAP);
        }
        // The menu last, above everything.
        v.extend(menu);
        (v, y + s(24))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_fluent::frame::ApproxMeasure;

    #[test]
    fn rows_open_areas() {
        let mut p = SettingsHome::new(Lang::Zh);
        let m = ApproxMeasure { dpi: 96 };
        let (els, _) = p.build(Rect::new(195, 0, 945, 700), 96, &m);
        let rows: Vec<SetSub> = els
            .iter()
            .filter_map(|e| match e {
                El::Row(_, HomeHit::Open(h), true) => Some(*h),
                _ => None,
            })
            .collect();
        assert_eq!(rows.len(), 10);
        assert!(rows.contains(&SetSub::Ntp));
        assert_eq!(rows[0], SetSub::Senders);
        p.click(HomeHit::Open(SetSub::Ups));
        assert_eq!(p.goto, Some(SetSub::Ups));
        // General: a new language rebuilds the window, the switch does not.
        assert!(els.iter().any(|e| matches!(e, El::Trigger(_, HomeHit::LangMenu, ..))));
        p.click(HomeHit::LangMenu);
        let (els, _) = p.build(Rect::new(195, 0, 945, 700), 96, &m);
        assert!(els.iter().any(|e| matches!(e, El::Menu(..))));
        p.click(HomeHit::Lang(3));
        assert_eq!(
            p.changed,
            Some((
                Prefs {
                    language: Some(Lang::Ja),
                    autostart: true
                },
                true
            ))
        );
        p.changed = None;
        p.click(HomeHit::Lang(3));
        assert_eq!(p.changed, None);
        p.click(HomeHit::Autostart);
        assert_eq!(
            p.changed,
            Some((
                Prefs {
                    language: Some(Lang::Ja),
                    autostart: false
                },
                false
            ))
        );
    }

    /// Doc §7.5: navigation cards 64 high, 4 apart; icon centred 28 from the left, text at 56;
    /// the chevron 24 from the right edge.
    #[test]
    fn navigation_cards_follow_the_spec() {
        let p = SettingsHome::new(Lang::Zh);
        let m = ApproxMeasure { dpi: 96 };
        let (els, _) = p.build(Rect::new(220, 0, 920, 700), 96, &m);
        let cards: Vec<Rect> = els
            .iter()
            .filter_map(|e| match e {
                El::Row(r, HomeHit::Open(_), true) => Some(*r),
                _ => None,
            })
            .collect();
        assert!(cards.iter().all(|r| r.h == 64), "{cards:?}");
        assert_eq!(cards[1].y - cards[0].bottom(), 4);
        let c = cards[0];
        let icon = els
            .iter()
            .find_map(|e| match e {
                El::Glyph(r, ..) if r.y >= c.y && r.bottom() <= c.bottom() && r.x < c.x + 50 => Some(*r),
                _ => None,
            })
            .unwrap();
        assert_eq!(icon.x + icon.w / 2, c.x + 28);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Text(r, ..) if r.x == c.x + 56 && r.y >= c.y && r.y < c.bottom())));
        assert!(els.iter().any(|e| matches!(e, El::Glyph(r, g, ..) if *g == CHEVRON_RIGHT && r.y >= c.y && r.y < c.bottom() && c.right() - (r.x + r.w / 2) == 24)));
    }
}
