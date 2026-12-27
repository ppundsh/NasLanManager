//! Overview page: one card per part of the system with the details that matter at a glance —
//! the service, the direct link, the NAS (system, volume rings, disks), the UPS (battery ring,
//! power state, the last 24 hours) and the receivers and forwarding. Each card opens its page.

use crate::bridge::{OverviewData, UiCommand, UiEvent};
use crate::form::{
    bw, chart_probe, donut, duration, event_icons, event_markers, legend, time_chart, El, Form, FormPage, Series, Tone,
};
use crate::text::{tr, Lang};
use crate::ui::{Page, ServiceView};
use nlm_core::config::NetworkMode;
use nlm_core::nas::{human_bytes, NasLink};
use nlm_core::net::DhcpState;
use nlm_core::ups::{CountdownReason, UpsLink};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverField {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverHit {
    Go(Page),
    Refresh,
}

pub struct OverviewPage {
    lang: Lang,
    form: Form<OverField>,
    pub data: Option<OverviewData>,
    pub service: ServiceView,
    pub connected: bool,
    pub cmds: Vec<UiCommand>,
    /// A card was clicked: the control center switches to this page.
    pub goto: Option<Page>,
    /// Local time offset (seconds) for chart read-outs.
    pub utc_offset: i64,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl OverviewPage {
    pub fn new(lang: Lang) -> Self {
        Self {
            lang,
            form: Form::default(),
            data: None,
            service: ServiceView::default(),
            connected: false,
            cmds: Vec::new(),
            goto: None,
            utc_offset: 0,
        }
    }

    pub fn load(&mut self) {
        self.cmds.push(UiCommand::LoadOverview);
    }

    /// Live updates pushed by the service keep the cards current between loads.
    pub fn apply(&mut self, ev: &UiEvent) {
        match ev {
            UiEvent::Overview(d) => self.data = Some((**d).clone()),
            UiEvent::UpsStatus(s) => {
                if let Some(d) = &mut self.data {
                    d.ups = Some((**s).clone());
                }
            }
            UiEvent::NasStatus(s) => {
                if let Some(d) = &mut self.data {
                    d.nas = Some((**s).clone());
                }
            }
            UiEvent::Dhcp(s) => {
                if let Some(d) = &mut self.data {
                    d.dhcp = Some(s.clone());
                }
            }
            UiEvent::ForwardStatus(s) => {
                if let Some(d) = &mut self.data {
                    d.forward = Some(s.clone());
                }
            }
            UiEvent::SmtpStatus(s) => {
                if let Some(d) = &mut self.data {
                    d.smtp = Some(s.clone());
                }
            }
            UiEvent::SyslogStatus(s) => {
                if let Some(d) = &mut self.data {
                    d.syslog = Some(s.clone());
                }
            }
            UiEvent::SnmpStatus(s) => {
                if let Some(d) = &mut self.data {
                    d.snmp = Some(s.clone());
                }
            }
            UiEvent::WebhookStatus(s) => {
                if let Some(d) = &mut self.data {
                    d.webhook = Some(s.clone());
                }
            }
            _ => {}
        }
    }

    /// Card frame with a title and a "details" button that opens `page`.
    #[allow(clippy::too_many_arguments)]
    fn card(&self, v: &mut Vec<El<OverHit, OverField>>, r: Rect, title: &str, page: Page, dpi: u32, ms: &dyn Measure) {
        let s = |x| scale(x, dpi);
        let pad = s(m::CARD_PAD);
        v.push(El::Card(r));
        v.push(El::Text(
            Rect::new(r.x + pad, r.y + s(12), r.w - 2 * pad - s(90), s(22)),
            title.into(),
            Font::CardTitle,
            Tone::Primary,
        ));
        let more = tr(self.lang, "詳細 ›", "Details ›");
        let w = bw(ms, more, dpi) - s(10);
        v.push(El::Subtle(
            Rect::new(r.right() - pad - w + s(6), r.y + s(8), w, s(28)),
            OverHit::Go(page),
            more.into(),
            true,
        ));
    }

    fn dot(v: &mut Vec<El<OverHit, OverField>>, x: i32, y: i32, dpi: u32, tone: Tone) {
        v.push(El::Dot(
            (x + scale(5, dpi)) as f32,
            (y + scale(10, dpi)) as f32,
            scale(5, dpi) as f32,
            tone,
            1.0,
        ));
    }

    /// "label   value" rows; returns the y below them.
    #[allow(clippy::too_many_arguments)]
    fn rows(
        v: &mut Vec<El<OverHit, OverField>>,
        x: i32,
        mut y: i32,
        w: i32,
        label_w: i32,
        rows: &[(String, String, Tone)],
        dpi: u32,
    ) -> i32 {
        for (k, val, tone) in rows {
            v.push(El::Text(
                Rect::new(x, y, label_w, scale(20, dpi)),
                k.clone(),
                Font::Caption,
                Tone::Secondary,
            ));
            v.push(El::Text(
                Rect::new(x + label_w, y, w - label_w, scale(20, dpi)),
                val.clone(),
                Font::Body,
                *tone,
            ));
            y += scale(24, dpi);
        }
        y
    }

    /// A thin usage bar with a caption on the left.
    #[allow(clippy::too_many_arguments)]
    fn bar(
        v: &mut Vec<El<OverHit, OverField>>,
        x: i32,
        y: i32,
        w: i32,
        label: String,
        pct: Option<f64>,
        warn: f64,
        dpi: u32,
    ) {
        let s = |x| scale(x, dpi);
        v.push(El::Text(
            Rect::new(x, y, s(110), s(20)),
            label,
            Font::Caption,
            Tone::Secondary,
        ));
        let b = Rect::new(x + s(110), y + s(7), w - s(170), s(8));
        v.push(El::Fill(b, Tone::Muted, 0.25));
        if let Some(p) = pct {
            let tone = if p >= warn { Tone::Caution } else { Tone::Accent };
            v.push(El::Fill(
                Rect::new(
                    b.x,
                    b.y,
                    ((b.w as f64 * p.clamp(0.0, 100.0) / 100.0) as i32).max(1),
                    b.h,
                ),
                tone,
                1.0,
            ));
        }
        v.push(El::Right(
            Rect::new(b.right(), y, s(60), s(20)),
            pct.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "—".into()),
            Font::Caption,
            Tone::Primary,
        ));
    }

    fn service_card(&self, v: &mut Vec<El<OverHit, OverField>>, r: Rect, dpi: u32, ms: &dyn Measure) {
        let l = self.lang;
        let s = |x| scale(x, dpi);
        let pad = s(m::CARD_PAD);
        self.card(
            v,
            r,
            tr(l, "背景服務與通知", "Service and notifications"),
            Page::Notifications,
            dpi,
            ms,
        );
        let ok = self.service.connected;
        let y = r.y + s(46);
        Self::dot(v, r.x + pad, y, dpi, if ok { Tone::Ok } else { Tone::Err });
        v.push(El::Text(
            Rect::new(r.x + pad + s(18), y, r.w - 2 * pad, s(20)),
            if ok {
                tr(l, "服務執行中", "Service running")
            } else {
                tr(l, "無法連線到服務", "Service not reachable")
            }
            .into(),
            Font::Body,
            if ok { Tone::Primary } else { Tone::Err },
        ));
        let cols = [
            (tr(l, "未讀", "Unread"), self.service.unread),
            (tr(l, "收件匣", "Inbox"), self.service.inbox),
            (tr(l, "封存", "Archived"), self.service.archived),
        ];
        let cw = (r.w - 2 * pad) / 3;
        for (i, (k, n)) in cols.iter().enumerate() {
            let cx = r.x + pad + i as i32 * cw;
            v.push(El::Text(
                Rect::new(cx, r.y + s(78), cw, s(18)),
                (*k).into(),
                Font::Caption,
                Tone::Secondary,
            ));
            v.push(El::Text(
                Rect::new(cx, r.y + s(96), cw, s(34)),
                n.to_string(),
                Font::Hero,
                if i == 0 && *n > 0 { Tone::Accent } else { Tone::Primary },
            ));
        }
    }

    fn link_card(&self, v: &mut Vec<El<OverHit, OverField>>, r: Rect, dpi: u32, ms: &dyn Measure) {
        let l = self.lang;
        let s = |x| scale(x, dpi);
        let pad = s(m::CARD_PAD);
        self.card(v, r, tr(l, "直連網路", "Direct link"), Page::Network, dpi, ms);
        let Some(d) = &self.data else { return };
        let mode = match d.mode {
            NetworkMode::Off => tr(l, "未管理", "Not managed"),
            NetworkMode::ManagedOnly => tr(l, "DHCP（無對外連線）", "DHCP (no internet)"),
            NetworkMode::ManagedWithNat => tr(l, "DHCP＋NAT", "DHCP + NAT"),
            NetworkMode::Ics => tr(l, "Windows 網際網路連線共用", "Windows ICS"),
        };
        let (dhcp, tone) = match d.dhcp.as_ref().map(|x| &x.state) {
            Some(DhcpState::Running) => (tr(l, "DHCP 執行中", "DHCP running").to_string(), Tone::Ok),
            Some(DhcpState::Disabled) | None => (tr(l, "DHCP 未執行", "DHCP off").to_string(), Tone::Muted),
            Some(DhcpState::Waiting(_)) => (tr(l, "DHCP 等待中", "DHCP waiting").to_string(), Tone::Caution),
            Some(DhcpState::Failed(e)) => (e.clone(), Tone::Err),
        };
        let t = now();
        let lease = d
            .dhcp
            .as_ref()
            .and_then(|x| x.leases.iter().find(|l| l.expires_at as i64 > t));
        let nas = lease
            .map(|le| {
                format!(
                    "{}{}",
                    le.ip,
                    le.label.as_deref().map(|x| format!("（{x}）")).unwrap_or_default()
                )
            })
            .or_else(|| {
                d.reservations
                    .first()
                    .map(|r| format!("{}（{}）", r.ip, tr(l, "保留", "reserved")))
            })
            .unwrap_or_else(|| "—".into());
        let rows = [
            (tr(l, "模式", "Mode").to_string(), mode.to_string(), Tone::Primary),
            (
                tr(l, "本機位址", "This PC").to_string(),
                d.host.map(|h| h.to_string()).unwrap_or_else(|| "—".into()),
                Tone::Primary,
            ),
            (tr(l, "DHCP", "DHCP").to_string(), dhcp, tone),
            (tr(l, "NAS 位址", "NAS address").to_string(), nas, Tone::Primary),
        ];
        Self::rows(v, r.x + pad, r.y + s(46), r.w - 2 * pad, s(90), &rows, dpi);
    }

    fn nas_card(&self, v: &mut Vec<El<OverHit, OverField>>, r: Rect, dpi: u32, ms: &dyn Measure) -> i32 {
        let l = self.lang;
        let s = |x| scale(x, dpi);
        let pad = s(m::CARD_PAD);
        let Some(d) = &self.data else {
            self.card(v, r, "NAS", Page::Nas, dpi, ms);
            return r.bottom();
        };
        let st = d.nas.clone().unwrap_or_default();
        // Height: header + system + volumes ring row + one line per disk.
        let vols = st.volumes.len().min(4);
        let ring_h = if vols > 0 { s(150) } else { 0 };
        // Disks in two columns when the card is wide enough.
        let disk_cols = if r.w >= s(640) { 2 } else { 1 };
        let disk_rows = st.disks.len().min(8).div_ceil(disk_cols) as i32;
        let h = s(46) + s(100) + ring_h + disk_rows * s(24) + s(16);
        let r = Rect::new(r.x, r.y, r.w, h.max(s(120)));
        let title = st
            .system
            .as_ref()
            .map(|x| format!("NAS · {} {}", x.model, x.hostname))
            .unwrap_or_else(|| "NAS".into());
        self.card(v, r, &title, Page::Nas, dpi, ms);
        let x = r.x + pad;
        let w = r.w - 2 * pad;
        let mut y = r.y + s(46);
        let (link, tone) = match &st.link {
            NasLink::Connected => (tr(l, "已連線", "Connected").to_string(), Tone::Ok),
            NasLink::Connecting => (tr(l, "連線中…", "Connecting…").to_string(), Tone::Caution),
            NasLink::Off if !d.nas_enabled => (
                tr(l, "未啟用（到 NAS 頁設定）", "Off (set it up on the NAS page)").to_string(),
                Tone::Muted,
            ),
            NasLink::Off => (tr(l, "未啟用", "Off").to_string(), Tone::Muted),
            NasLink::Failed(e) => (e.clone(), Tone::Err),
        };
        Self::dot(v, x, y, dpi, tone);
        let mut head = link;
        if let Some(sys) = &st.system {
            if !sys.firmware.is_empty() {
                head.push_str(&format!(" · QTS {}", sys.firmware));
            }
            if let Some(u) = sys.uptime_secs {
                head.push_str(&format!(" · {}{}", tr(l, "已開機 ", "up "), duration(l, u)));
            }
        }
        v.push(El::Text(
            Rect::new(x + s(18), y, w - s(18), s(20)),
            head,
            Font::Body,
            Tone::Primary,
        ));
        y += s(28);
        let sys = st.system.clone().unwrap_or_default();
        let half = (w - s(24)) / 2;
        let mem = match (sys.mem_total_mb, sys.mem_free_mb) {
            (Some(t), Some(f)) if t > 0.0 => Some((t - f) / t * 100.0),
            _ => None,
        };
        Self::bar(v, x, y, half, tr(l, "CPU", "CPU").into(), sys.cpu_percent, 90.0, dpi);
        Self::bar(
            v,
            x + half + s(24),
            y,
            half,
            tr(l, "記憶體", "Memory").into(),
            mem,
            90.0,
            dpi,
        );
        y += s(28);
        let temps = [
            (tr(l, "CPU 溫度", "CPU temp"), sys.cpu_temp_c),
            (tr(l, "系統溫度", "System temp"), sys.sys_temp_c),
        ];
        let mut tx = x;
        for (k, t) in temps {
            v.push(El::Text(
                Rect::new(tx, y, s(200), s(20)),
                format!("{k} {}", t.map(|t| format!("{t:.0} °C")).unwrap_or_else(|| "—".into())),
                Font::Caption,
                Tone::Secondary,
            ));
            tx += s(170);
        }
        if let Some((_, rpm)) = sys.fans.first() {
            v.push(El::Text(
                Rect::new(tx, y, s(200), s(20)),
                format!("{} {rpm} RPM", tr(l, "風扇", "Fan")),
                Font::Caption,
                Tone::Secondary,
            ));
        }
        y += s(44);
        // Volume rings.
        if vols > 0 {
            let cell = w / vols as i32;
            for (i, vol) in st.volumes.iter().take(4).enumerate() {
                let cx = x + i as i32 * cell + cell / 2;
                let rad = s(42) as f32;
                let cy = y + s(46);
                let used = vol.used_percent();
                let tone = if used.is_some_and(|p| p >= 90.0) {
                    Tone::Caution
                } else {
                    Tone::Accent
                };
                donut(
                    v,
                    cx as f32,
                    cy as f32,
                    rad,
                    s(12) as f32,
                    &[(used.unwrap_or(0.0) / 100.0, tone)],
                );
                v.push(El::Center(
                    Rect::new(cx - s(40), cy - s(14), s(80), s(28)),
                    used.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "—".into()),
                    Font::Section,
                    Tone::Primary,
                ));
                v.push(El::Center(
                    Rect::new(cx - cell / 2, cy + s(54), cell, s(20)),
                    vol.name.clone(),
                    Font::BodyStrong,
                    Tone::Primary,
                ));
                let sub = match (vol.free_bytes, vol.total_bytes) {
                    (Some(f), Some(t)) => match l {
                        Lang::Zh => format!("剩餘 {} / {}", human_bytes(f), human_bytes(t)),
                        Lang::En => format!("{} free of {}", human_bytes(f), human_bytes(t)),
                        Lang::Ja => format!("空き {} / {}", human_bytes(f), human_bytes(t)),
                    },
                    _ => vol.status.clone(),
                };
                v.push(El::Center(
                    Rect::new(cx - cell / 2, cy + s(74), cell, s(18)),
                    sub,
                    Font::Caption,
                    Tone::Secondary,
                ));
            }
            y += ring_h;
        }
        // Disks: in columns, filled row by row (1 2 / 3 4); state on the right of each column.
        let gap = s(32);
        let colw = (r.right() - pad - x - gap * (disk_cols as i32 - 1)) / disk_cols as i32;
        let _ = w;
        for (i, dk) in st.disks.iter().take(8).enumerate() {
            let col = (i % disk_cols) as i32;
            let cx = x + col * (colw + gap);
            let y = y + (i / disk_cols) as i32 * s(24);
            let tone = if !dk.healthy() { Tone::Err } else { Tone::Ok };
            Self::dot(v, cx, y, dpi, tone);
            v.push(El::Text(
                Rect::new(cx + s(18), y, colw - s(18) - s(110), s(20)),
                format!("{} {} · {} · {}", tr(l, "硬碟", "Disk"), dk.slot, dk.model, dk.capacity),
                Font::Body,
                Tone::Primary,
            ));
            v.push(El::Right(
                Rect::new(cx + colw - s(110), y, s(110), s(20)),
                format!(
                    "{} · {}",
                    if dk.health.is_empty() { "—" } else { &dk.health },
                    dk.temp_c.map(|t| format!("{t:.0} °C")).unwrap_or_else(|| "—".into())
                ),
                Font::Caption,
                tone,
            ));
        }
        r.bottom()
    }

    /// The UPS card puts its chart beside the ring and figures from this width on.
    fn ups_wide(w: i32, dpi: u32) -> bool {
        w >= scale(820, dpi)
    }

    fn ups_card(&self, v: &mut Vec<El<OverHit, OverField>>, r: Rect, dpi: u32, ms: &dyn Measure) {
        let l = self.lang;
        let s = |x| scale(x, dpi);
        let pad = s(m::CARD_PAD);
        let d = self.data.as_ref();
        let st = d.and_then(|d| d.ups.clone()).unwrap_or_default();
        let vals = st.values.clone().unwrap_or_default();
        let title = [vals.manufacturer.clone(), vals.model.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let title = if title.is_empty() {
            "UPS".to_string()
        } else {
            format!("UPS · {title}")
        };
        self.card(v, r, &title, Page::Ups, dpi, ms);
        let x = r.x + pad;
        // Wide card: ring and figures on the left, vertically centred, the 24-hour chart on
        // their right.
        let wide = Self::ups_wide(r.w, dpi);
        let block_h = s(108);
        let y = if wide {
            let top = r.y + s(46);
            top + ((r.bottom() - s(12) - top - block_h) / 2).max(0)
        } else {
            r.y + s(46)
        };
        let connected = st.link == UpsLink::Connected;
        // Battery ring.
        let rad = s(44) as f32;
        let (cx, cy) = (x + s(52), y + s(54));
        let charge = vals.battery_charge.filter(|_| connected);
        let tone = if vals.flag("LB") || charge.is_some_and(|c| c < 30.0) {
            Tone::Err
        } else if vals.flag("OB") {
            Tone::Caution
        } else {
            Tone::Ok
        };
        donut(
            v,
            cx as f32,
            cy as f32,
            rad,
            s(12) as f32,
            &[(charge.unwrap_or(0.0) / 100.0, tone)],
        );
        v.push(El::Center(
            Rect::new(cx - s(40), cy - s(14), s(80), s(28)),
            charge.map(|c| format!("{c:.0}%")).unwrap_or_else(|| "—".into()),
            Font::Section,
            Tone::Primary,
        ));
        let left_w = s(380);
        let rx = x + s(120);
        let rw = if wide { x + left_w - rx } else { r.right() - pad - rx };
        let (state, stone) = match &st.link {
            UpsLink::Connected => {
                let words = crate::text::ups_words(&vals.status, l).join(" · ");
                (words, tone)
            }
            UpsLink::Off if !d.is_some_and(|d| d.ups_enabled) => (
                tr(
                    l,
                    "未啟用（到 UPS 頁設定 NUT 伺服器）",
                    "Off (set the NUT server on the UPS page)",
                )
                .into(),
                Tone::Muted,
            ),
            UpsLink::Off => (tr(l, "未啟用", "Off").into(), Tone::Muted),
            UpsLink::Connecting => (tr(l, "連線中…", "Connecting…").into(), Tone::Caution),
            UpsLink::Failed(e) => (e.clone(), Tone::Err),
        };
        v.push(El::Text(Rect::new(rx, y, rw, s(22)), state, Font::BodyStrong, stone));
        let f = |x: Option<f64>, u: &str| x.map(|v| format!("{v:.0}{u}")).unwrap_or_else(|| "—".into());
        let rows = [
            (
                tr(l, "剩餘時間", "Runtime").to_string(),
                vals.runtime()
                    .map(|(r, _)| duration(l, r.max(0.0) as u64))
                    .unwrap_or_else(|| "—".into()),
                Tone::Primary,
            ),
            (
                tr(l, "負載／功率", "Load / power").to_string(),
                format!("{} · {}", f(vals.load, " %"), f(vals.power_watts, " W")),
                Tone::Primary,
            ),
            (
                tr(l, "輸入／輸出", "Input / output").to_string(),
                format!("{} · {}", f(vals.input_voltage, " V"), f(vals.output_voltage, " V")),
                Tone::Primary,
            ),
        ];
        Self::rows(v, rx, y + s(28), rw, s(90), &rows, dpi);
        // Where the countdown line ends: a narrow card's chart starts below it.
        let mut note_bottom = r.y;
        if let Some(c) = st.countdown {
            let text = |secs: u64| {
                use nlm_core::ups::StopAction::{Hibernate, Shutdown, Sleep};
                let action = match l {
                    Lang::Zh => match c.action {
                        Shutdown => "關機",
                        Hibernate => "休眠",
                        Sleep => "睡眠",
                    },
                    Lang::En => match c.action {
                        Shutdown => "shutting down",
                        Hibernate => "hibernating",
                        Sleep => "going to sleep",
                    },
                    Lang::Ja => match c.action {
                        Shutdown => "シャットダウン",
                        Hibernate => "休止状態",
                        Sleep => "スリープ",
                    },
                };
                match (c.reason, l) {
                    (CountdownReason::LowBattery, Lang::Zh) => {
                        format!("電量不足：{secs} 秒後{action}（到 UPS 頁取消）")
                    }
                    (CountdownReason::LowBattery, Lang::En) => {
                        format!("Battery low: {action} in {secs} s (cancel on the UPS page)")
                    }
                    (CountdownReason::LowBattery, Lang::Ja) => {
                        format!("残量低下：{secs} 秒後に{action}（UPS ページで中止）")
                    }
                    (CountdownReason::LinkLost, Lang::Zh) => {
                        format!("停電期間失去 UPS 連線：{secs} 秒後{action}（到 UPS 頁取消）")
                    }
                    (CountdownReason::LinkLost, Lang::En) => {
                        format!("UPS connection lost during a power cut: {action} in {secs} s (cancel on the UPS page)")
                    }
                    (CountdownReason::LinkLost, Lang::Ja) => {
                        format!("停電中に UPS との接続が失われました：{secs} 秒後に{action}（UPS ページで中止）")
                    }
                }
            };
            let tw = if wide { left_w } else { r.w - 2 * pad };
            // Sized for the longest countdown, so the chart does not move while it counts.
            let lines = crate::ups::line_count(ms, &text(crate::ups::MAX_COUNTDOWN), Font::BodyStrong, tw);
            let text = text(c.remaining_secs);
            let line = Rect::new(x, y + block_h, tw, lines * s(18) + s(2));
            v.push(if lines > 1 {
                El::Para(line, text, Font::BodyStrong, Tone::Err)
            } else {
                El::Text(line, text, Font::BodyStrong, Tone::Err)
            });
            note_bottom = line.bottom();
        }
        // The last 24 hours.
        let hist = d.map(|d| d.ups_history.as_slice()).unwrap_or(&[]);
        let area = if wide {
            let ax = x + left_w + s(24);
            Rect::new(
                ax,
                r.y + s(50),
                r.right() - pad - ax,
                r.bottom() - s(34) - (r.y + s(50)),
            )
        } else {
            let top = (r.y + s(184)).max(note_bottom + s(4));
            Rect::new(x, top, r.w - 2 * pad, r.bottom() - s(34) - top)
        };
        if hist.len() >= 2 && area.h > s(30) {
            let t1 = now();
            let t0 = t1 - 86_400;
            let pts = |g: &dyn Fn(&nlm_core::ups::UpsSample) -> Option<f64>| -> Vec<(i64, f64)> {
                hist.iter().filter_map(|x| g(x).map(|v| (x.ts, v))).collect()
            };
            let bands: Vec<(i64, i64, Tone)> = hist
                .windows(2)
                .filter(|w| w[0].status.split_whitespace().any(|f| f == "OB"))
                .map(|w| (w[0].ts, w[1].ts, Tone::Caution))
                .collect();
            let off = self.utc_offset;
            let markers = crate::ups::UpsPage::markers(d.and_then(|d| d.ups.as_ref()));
            let marks = event_markers(v, area, dpi, s(34), t0, t1, &markers, &|ts| {
                crate::inbox::full_time(ts, off)
            });
            let (charge, load) = (pts(&|x| x.charge), pts(&|x| x.load));
            time_chart(
                v,
                area,
                dpi,
                s(34),
                t0,
                t1,
                0.0,
                100.0,
                &[(0.0, "0".into()), (100.0, "100".into())],
                &bands,
                &[
                    Series {
                        points: charge.clone(),
                        tone: Tone::Accent,
                        width: s(2) as f32,
                        gap_zero: false,
                    },
                    Series {
                        points: load.clone(),
                        tone: Tone::Secondary,
                        width: s(2) as f32,
                        gap_zero: true,
                    },
                ],
            );
            event_icons(v, area, dpi, s(34), t0, t1, &markers);
            v.push(El::Probe(Box::new(
                chart_probe(
                    area,
                    s(34),
                    t0,
                    t1,
                    0.0,
                    100.0,
                    &[
                        (tr(l, "電量", "Charge"), " %", &charge, Tone::Accent),
                        (tr(l, "負載", "Load"), " %", &load, Tone::Secondary),
                    ],
                    &|ts| crate::inbox::full_time(ts, off),
                )
                .with_markers(marks),
            )));
            v.push(El::Text(
                Rect::new(area.x, r.bottom() - s(26), s(160), s(20)),
                tr(l, "過去 24 小時", "Last 24 hours").into(),
                Font::Caption,
                Tone::Muted,
            ));
            legend(
                v,
                r.right() - pad,
                r.bottom() - s(26),
                &[
                    (tr(l, "電量", "Charge"), Tone::Accent, false),
                    (tr(l, "負載", "Load"), Tone::Secondary, false),
                    (tr(l, "電池供電", "On battery"), Tone::Caution, true),
                ],
                true,
                dpi,
                ms,
            );
        }
    }
}

impl FormPage for OverviewPage {
    type H = OverHit;
    type F = OverField;

    fn form(&self) -> &Form<OverField> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<OverField> {
        &mut self.form
    }

    fn order(&self) -> Vec<OverField> {
        Vec::new()
    }

    fn click(&mut self, h: OverHit) {
        match h {
            OverHit::Go(p) => self.goto = Some(p),
            OverHit::Refresh => self.load(),
        }
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<OverHit, OverField>>, i32) {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let gap = s(m::CARD_GAP).max(s(12));
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        v.push(El::Icon(
            Rect::new(x + cw - s(32), y - s(46), s(32), s(32)),
            OverHit::Refresh,
            crate::form::REFRESH,
            tr(l, "重新整理", "Refresh").into(),
            self.connected,
        ));
        // Two columns when there is room, one otherwise.
        let two = cw >= s(640);
        let colw = if two { (cw - gap) / 2 } else { cw };
        let h1 = s(150);
        let a = Rect::new(x, y, colw, h1);
        self.service_card(&mut v, a, dpi, ms);
        let b = if two {
            Rect::new(x + colw + gap, y, colw, h1)
        } else {
            Rect::new(x, a.bottom() + gap, cw, h1)
        };
        self.link_card(&mut v, b, dpi, ms);
        y = b.bottom() + gap;
        y = self.nas_card(&mut v, Rect::new(x, y, cw, 0), dpi, ms) + gap;
        let h3 = if Self::ups_wide(cw, dpi) { s(220) } else { s(330) };
        let c = Rect::new(x, y, cw, h3);
        self.ups_card(&mut v, c, dpi, ms);
        y = c.bottom() + gap;
        if self.data.is_none() && self.connected {
            v.push(El::Text(
                Rect::new(x, y, cw, s(20)),
                tr(l, "載入中…", "Loading…").into(),
                Font::Caption,
                Tone::Muted,
            ));
            y += s(28);
        }
        (v, y + s(16))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::nas::{NasDisk, NasStatus, NasSystem, NasVolume};
    use nlm_core::ups::{UpsStatus, UpsValues};
    use nlm_fluent::frame::{ApproxMeasure, Frame};
    use nlm_fluent::theme::Theme;

    /// The UPS card's countdown line says why it counts, wraps inside the card and stays
    /// clear of the chart.
    #[test]
    fn countdown_line_names_the_reason() {
        use nlm_core::ups::CountdownReason::{LinkLost, LowBattery};
        let m = ApproxMeasure { dpi: 96 };
        for (lang, reason, want) in [
            (Lang::Zh, LowBattery, "電量不足：30 秒後關機（到 UPS 頁取消）"),
            (
                Lang::En,
                LowBattery,
                "Battery low: shutting down in 30 s (cancel on the UPS page)",
            ),
            (
                Lang::Ja,
                LowBattery,
                "残量低下：30 秒後にシャットダウン（UPS ページで中止）",
            ),
            (
                Lang::Zh,
                LinkLost,
                "停電期間失去 UPS 連線：30 秒後關機（到 UPS 頁取消）",
            ),
            (
                Lang::En,
                LinkLost,
                "UPS connection lost during a power cut: shutting down in 30 s (cancel on the UPS page)",
            ),
            (
                Lang::Ja,
                LinkLost,
                "停電中に UPS との接続が失われました：30 秒後にシャットダウン（UPS ページで中止）",
            ),
        ] {
            let mut p = OverviewPage::new(lang);
            p.connected = true;
            p.apply(&UiEvent::Overview(Box::new(OverviewData {
                ups: Some(UpsStatus {
                    link: UpsLink::Connected,
                    countdown: Some(nlm_core::ups::Countdown {
                        action: nlm_core::ups::StopAction::Shutdown,
                        remaining_secs: 30,
                        reason,
                        remaining_ms: 30_000,
                    }),
                    ..Default::default()
                }),
                ups_history: (0..10)
                    .map(|i| nlm_core::ups::UpsSample {
                        ts: now() - 3600 + i * 300,
                        charge: Some(90.0),
                        status: "OB".into(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })));
            for width in [420, 945] {
                let (els, _) = p.build(Rect::new(195, 0, width, 700), 96, &m);
                let (r, font) = els
                    .iter()
                    .find_map(|e| match e {
                        El::Text(r, t, font, _) | El::Para(r, t, font, _) if t == want => Some((*r, *font)),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("{want}"));
                let lines = crate::ups::line_count(&m, &want.replace("30", "3600"), font, r.w);
                let bottom = r.y + lines * 18;
                let card = els
                    .iter()
                    .find_map(|e| match e {
                        El::Card(c) if c.contains(r.x, r.y) => Some(*c),
                        _ => None,
                    })
                    .unwrap();
                assert!(card.bottom() >= bottom, "{want} at {width}");
                let chart = els
                    .iter()
                    .find_map(|e| match e {
                        El::Probe(probe) => Some(probe.area),
                        _ => None,
                    })
                    .expect("a chart");
                let below = chart.y >= bottom;
                let beside = chart.x >= r.right();
                assert!(below || beside, "{want} under the chart at {width}");
                assert_eq!(
                    lines > 1,
                    els.iter().any(|e| matches!(e, El::Para(_, t, ..) if t == want)),
                    "{want} wraps at {width}"
                );
            }
        }
    }

    /// The countdown line names the action that will run, for both reasons.
    #[test]
    fn countdown_line_names_the_action() {
        use nlm_core::ups::CountdownReason::{LinkLost, LowBattery};
        use nlm_core::ups::StopAction::{Hibernate, Shutdown, Sleep};
        let m = ApproxMeasure { dpi: 96 };
        let words = |lang, action| match (lang, action) {
            (Lang::Zh, Shutdown) => "秒後關機",
            (Lang::Zh, Hibernate) => "秒後休眠",
            (Lang::Zh, Sleep) => "秒後睡眠",
            (Lang::En, Shutdown) => "shutting down in",
            (Lang::En, Hibernate) => "hibernating in",
            (Lang::En, Sleep) => "going to sleep in",
            (Lang::Ja, Shutdown) => "秒後にシャットダウン（",
            (Lang::Ja, Hibernate) => "秒後に休止状態（",
            (Lang::Ja, Sleep) => "秒後にスリープ（",
        };
        for lang in [Lang::Zh, Lang::En, Lang::Ja] {
            for reason in [LowBattery, LinkLost] {
                for action in [Shutdown, Hibernate, Sleep] {
                    let mut p = OverviewPage::new(lang);
                    p.connected = true;
                    p.apply(&UiEvent::Overview(Box::new(OverviewData {
                        ups: Some(UpsStatus {
                            countdown: Some(nlm_core::ups::Countdown {
                                action,
                                remaining_secs: 30,
                                reason,
                                remaining_ms: 30_000,
                            }),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })));
                    let (els, _) = p.build(Rect::new(195, 0, 945, 700), 96, &m);
                    let want = words(lang, action);
                    assert!(
                        els.iter()
                            .any(|e| matches!(e, El::Text(_, t, ..) | El::Para(_, t, ..) if t.contains(want))),
                        "{want}"
                    );
                }
            }
        }
    }

    #[test]
    fn cards_rings_and_navigation() {
        let mut p = OverviewPage::new(Lang::Zh);
        p.connected = true;
        p.service.connected = true;
        p.load();
        assert_eq!(p.cmds.last(), Some(&UiCommand::LoadOverview));
        p.apply(&UiEvent::Overview(Box::new(OverviewData {
            nas: Some(NasStatus {
                link: NasLink::Connected,
                system: Some(NasSystem {
                    model: "TS-453B".into(),
                    cpu_percent: Some(12.0),
                    ..Default::default()
                }),
                volumes: vec![NasVolume {
                    name: "DataVol1".into(),
                    total_bytes: Some(4_000_000_000_000),
                    free_bytes: Some(1_000_000_000_000),
                    ..Default::default()
                }],
                disks: vec![NasDisk {
                    slot: "1".into(),
                    health: "Good".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ups: Some(UpsStatus {
                link: UpsLink::Connected,
                values: Some(UpsValues {
                    status: "OL CHRG".into(),
                    battery_charge: Some(87.0),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ups_history: (0..10)
                .map(|i| nlm_core::ups::UpsSample {
                    ts: now() - 3600 + i * 300,
                    charge: Some(90.0),
                    load: Some(20.0),
                    status: "OL".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })));
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let (els, h) = p.build(panel, 96, &m);
        let texts: Vec<&str> = els
            .iter()
            .filter_map(|e| match e {
                El::Center(_, t, ..) | El::Text(_, t, ..) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"75%"), "volume ring: {texts:?}");
        assert!(texts.contains(&"87%"), "battery ring");
        assert!(h > 700);
        p.click(OverHit::Go(Page::Nas));
        assert_eq!(p.goto, Some(Page::Nas));
        let t = Theme::new(false, nlm_fluent::theme::Accent::default());
        let mut f = Frame::default();
        p.page_paint(&mut f, panel, 96, &t, &m, None, None);
    }
}
