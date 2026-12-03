//! NAS status page (M6, QNAP): system, disks with SMART health and temperature, volumes, and
//! the login settings (applied through UAC).

use crate::bridge::{ConfigChange, NasView, UiCommand, UiEvent};
use crate::form::{
    begin_card, begin_dialog, bw, card_header, duration, end_card, end_dialog, field_row, header_mid, label_w,
    row_label, seam, value_rows, Built, El, Form, FormPage, Tone, CHEVRON_DOWN, CHEVRON_UP,
};
use crate::text::{tr, Lang};
use nlm_core::nas::{human_bytes, NasConfig, NasLink, NasStatus};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput as ti;
use nlm_fluent::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NasField {
    Url,
    User,
    Password,
    Poll,
    DiskTemp,
    VolumeWarn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NasHit {
    Refresh,
    Enabled,
    Verify,
    UseDirect,
    Test,
    Edit(NasSect),
    Save,
    Cancel,
    /// Show / hide the details of disk i.
    Disk(usize),
    /// Open the QTS web interface (its firmware update).
    OpenQts,
}

/// The settings cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NasSect {
    Conn,
    Alerts,
}

/// A disk detail as QTS names it → (label, value) in plain words.
pub fn disk_detail(k: &str, v: &str, l: Lang) -> (String, String) {
    let label = match k {
        "Disk_Status" => tr(l, "磁碟狀態", "Disk status"),
        "io_health" => tr(l, "I/O 健康", "I/O health"),
        "LastTestSts" => tr(l, "上次 SMART 測試結果", "Last SMART test result"),
        "LastTestType" => tr(l, "上次 SMART 測試類型", "Last SMART test type"),
        "LastTestTime" => tr(l, "上次 SMART 測試時間", "Last SMART test"),
        "FirmVersion" => tr(l, "硬碟韌體", "Disk firmware"),
        "ATAVersion" => tr(l, "ATA 版本", "ATA version"),
        _ => k,
    };
    let value = match (k, v.trim()) {
        ("Disk_Status", "0") => tr(l, "正常", "Normal").to_string(),
        ("io_health", "OK") if l != Lang::En => tr(l, "正常", "OK").to_string(),
        ("LastTestSts", "0") => tr(l, "完成，未發現錯誤", "Completed without error").to_string(),
        ("LastTestType", "1") => tr(l, "快速測試", "Rapid test").to_string(),
        ("LastTestType", "2") => tr(l, "完整測試", "Complete test").to_string(),
        _ => v.trim().to_string(),
    };
    (label.to_string(), value)
}

pub struct NasPage {
    lang: Lang,
    view: Option<NasView>,
    /// Disks whose details are open (by slot).
    open: std::collections::HashSet<String>,
    enabled: bool,
    verify: bool,
    editing: Option<NasSect>,
    /// This instance is the NAS part of the Settings page.
    settings_mode: bool,
    form: Form<NasField>,
    test: Option<Result<Box<NasStatus>, String>>,
    working: bool,
    busy: bool,
    result: Option<Result<Vec<String>, String>>,
    pub connected: bool,
    pub cmds: Vec<UiCommand>,
}

fn digits(c: char) -> bool {
    c.is_ascii_digit()
}

impl NasPage {
    pub fn new(lang: Lang) -> Self {
        let mut p = Self {
            lang,
            view: None,
            enabled: false,
            verify: false,
            editing: None,
            settings_mode: false,
            form: Form::default(),
            open: Default::default(),
            test: None,
            working: false,
            busy: false,
            result: None,
            connected: false,
            cmds: Vec::new(),
        };
        p.fill(&NasConfig::default());
        p
    }

    /// The link state, once loaded.
    pub fn link(&self) -> Option<nlm_core::nas::NasLink> {
        self.view.as_ref().map(|v| v.status.link.clone())
    }

    /// The NAS settings shown on the Settings page.
    pub fn settings(lang: Lang) -> Self {
        let mut p = Self::new(lang);
        p.settings_mode = true;
        p
    }

    pub fn load(&mut self) {
        self.cmds.push(UiCommand::LoadNas);
    }

    fn fill(&mut self, c: &NasConfig) {
        use NasField::*;
        let f = &mut self.form;
        f.set(Url, &c.url, 200, ti::any_char, false);
        // The account is never sent back by the service: both boxes start empty and are masked.
        f.set(User, "", 64, ti::any_char, true);
        f.set(Password, "", 128, ti::any_char, true);
        f.set(Poll, &c.poll_minutes.to_string(), 4, digits, false);
        f.set(DiskTemp, &c.disk_temp_warn.to_string(), 3, digits, false);
        f.set(VolumeWarn, &c.volume_warn_percent.to_string(), 3, digits, false);
        for (field, d) in [(Poll, "5"), (DiskTemp, "55"), (VolumeWarn, "90")] {
            f.set_default(field, d);
        }
        self.enabled = c.enabled;
        self.verify = c.verify_tls;
    }

    fn current(&self) -> Result<NasConfig, String> {
        use NasField::*;
        let l = self.lang;
        let t = |f| self.form.text(f).trim().to_string();
        let n = |f, what: &str| -> Result<u32, String> {
            t(f).parse::<u32>()
                .map_err(|_| format!("{what}{}", tr(l, "需為數字", " must be a number")))
        };
        let c = NasConfig {
            enabled: self.enabled,
            url: t(Url).trim_end_matches('/').to_string(),
            legacy_username: String::new(),
            verify_tls: self.verify,
            poll_minutes: n(Poll, tr(l, "更新間隔", "Interval"))?,
            disk_temp_warn: n(DiskTemp, tr(l, "硬碟溫度", "Disk temperature"))?,
            volume_warn_percent: n(VolumeWarn, tr(l, "儲存區使用率", "Volume usage"))?,
        };
        match c.issue() {
            Some(e) => Err(e.into()),
            None => Ok(c),
        }
    }

    /// A card is open for editing.
    fn dirty(&self) -> bool {
        self.editing.is_some()
    }

    /// The address differs from the saved one, or certificate checks are being turned off
    /// for https: the service then deletes the stored account (F1b), so it must be entered
    /// again. Turning checks on, or the switch with plain http, keeps it.
    fn url_changed(&self) -> bool {
        let norm = |s: &str| s.trim().trim_end_matches('/').to_ascii_lowercase();
        let url = norm(&self.form.text(NasField::Url));
        self.editing == Some(NasSect::Conn)
            && self.view.as_ref().is_some_and(|v| {
                norm(&v.config.url) != url || (url.starts_with("https://") && v.config.verify_tls && !self.verify)
            })
    }

    /// The URL in the box is https (the certificate switch applies).
    fn https(&self) -> bool {
        self.form
            .text(NasField::Url)
            .trim()
            .to_ascii_lowercase()
            .starts_with("https://")
    }

    /// Stored user name / password usable for what is in the boxes.
    fn stored(&self) -> (bool, bool) {
        let st = self.view.as_ref().map(|v| &v.status);
        let keep = !self.url_changed();
        (
            keep && st.is_some_and(|s| s.username_set),
            keep && st.is_some_and(|s| s.password_set),
        )
    }

    fn save(&mut self, c: NasConfig) {
        if self.busy {
            return;
        }
        let pw = self.form.text(NasField::Password);
        let user = self.form.text(NasField::User).trim().to_string();
        if let Some(e) = (!user.is_empty())
            .then(|| nlm_core::nas::username_issue(&user))
            .flatten()
        {
            self.result = Some(Err(e.into()));
            return;
        }
        let (user_set, pw_set) = self.stored();
        if c.enabled && user.is_empty() && !user_set {
            self.result = Some(Err(tr(self.lang, "請輸入 NAS 帳號", "Enter the NAS user name").into()));
            self.editing = Some(NasSect::Conn);
            return;
        }
        if c.enabled && pw.is_empty() && !pw_set {
            self.result = Some(Err(tr(self.lang, "請輸入密碼", "Enter a password").into()));
            self.editing = Some(NasSect::Conn);
            return;
        }
        self.busy = true;
        self.result = None;
        self.cmds.push(UiCommand::ApplyConfig(Box::new(ConfigChange::Nas {
            nas: c,
            username: (!user.is_empty()).then_some(Some(user)),
            password: (!pw.is_empty()).then_some(Some(pw)),
        })));
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Nas(v) => {
                let keep = self.dirty() && self.view.as_ref().is_some_and(|o| o.config == v.config);
                if !keep {
                    self.fill(&v.config);
                }
                self.view = Some(*v);
            }
            UiEvent::NasStatus(st) => {
                if let Some(v) = &mut self.view {
                    v.status = *st;
                }
            }
            UiEvent::NasTested(r) => {
                self.working = false;
                self.test = Some(r);
            }
            UiEvent::NetworkApplied(r) if self.busy => {
                self.busy = false;
                if r.is_ok() {
                    self.editing = None;
                    self.form.refresh(NasField::Password, "");
                    self.form.refresh(NasField::User, "");
                }
                self.result = Some(r);
                self.load();
            }
            UiEvent::Error(e) if self.busy => {
                self.busy = false;
                self.result = Some(Err(e));
            }
            _ => {}
        }
    }

    /// The status to show: the service's, or a test result before anything is saved.
    fn shown(&self) -> Option<&NasStatus> {
        match (&self.test, self.view.as_ref().map(|v| &v.status)) {
            (_, Some(s)) if s.system.is_some() => Some(s),
            (Some(Ok(t)), _) => Some(t),
            (_, s) => s,
        }
    }
}

impl FormPage for NasPage {
    type H = NasHit;
    type F = NasField;

    fn form(&self) -> &Form<NasField> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<NasField> {
        &mut self.form
    }

    fn order(&self) -> Vec<NasField> {
        use NasField::*;
        vec![Url, User, Password, Poll, DiskTemp, VolumeWarn]
    }

    fn placeholder(&self, f: NasField, ph: &'static str) -> &'static str {
        let (user_set, pw_set) = self.stored();
        if (f == NasField::Password && pw_set) || (f == NasField::User && user_set) {
            tr(self.lang, "（不變更）", "(unchanged)")
        } else {
            ph
        }
    }

    fn click(&mut self, h: NasHit) {
        match h {
            NasHit::Refresh => self.cmds.push(UiCommand::NasRefresh),
            NasHit::OpenQts => {
                if let Some(v) = &self.view {
                    if !v.config.url.is_empty() {
                        self.cmds.push(UiCommand::OpenUrl(v.config.url.clone()));
                    }
                }
            }
            NasHit::Disk(i) => {
                if let Some(d) = self.shown().and_then(|s| s.disks.get(i)).map(|d| d.slot.clone()) {
                    if !self.open.remove(&d) {
                        self.open.insert(d);
                    }
                }
            }
            NasHit::Enabled => {
                let Some(mut c) = self.view.as_ref().map(|v| v.config.clone()) else {
                    return;
                };
                c.enabled = !c.enabled;
                let has_account = self
                    .view
                    .as_ref()
                    .is_some_and(|v| v.status.username_set && v.status.password_set);
                if c.issue().is_some() || (c.enabled && !has_account) {
                    // Nothing to log in with yet: open the card instead.
                    self.fill(&c);
                    self.editing = Some(NasSect::Conn);
                } else {
                    self.enabled = c.enabled;
                    self.save(c);
                }
            }
            NasHit::Edit(sect) => {
                if let Some(v) = self.view.clone() {
                    self.fill(&v.config);
                }
                self.result = None;
                self.test = None;
                self.editing = Some(sect);
            }
            NasHit::Cancel => {
                if let Some(v) = self.view.clone() {
                    self.fill(&v.config);
                }
                self.editing = None;
                self.result = None;
            }
            NasHit::Save => match self.current() {
                Ok(c) => self.save(c),
                Err(e) => self.result = Some(Err(e)),
            },
            NasHit::Verify => self.verify = !self.verify,
            NasHit::UseDirect => {
                if let Some(r) = self.view.as_ref().and_then(|v| v.reservations.first()) {
                    let url = format!("http://{}:8080", r.ip);
                    self.form.refresh(NasField::Url, &url);
                }
            }
            NasHit::Test => {
                let pw = self.form.text(NasField::Password);
                self.working = true;
                self.test = None;
                self.cmds.push(UiCommand::NasTest {
                    url: self.form.text(NasField::Url).trim().trim_end_matches('/').to_string(),
                    username: Some(self.form.text(NasField::User).trim().to_string()).filter(|u| !u.is_empty()),
                    password: (!pw.is_empty()).then_some(pw),
                    verify_tls: self.verify,
                });
            }
        }
    }

    fn modal(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<NasHit, NasField>>> {
        self.edit_dialog(panel, dpi, ms)
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<NasHit, NasField>>, i32) {
        if self.settings_mode {
            return self.build_settings(panel, dpi, ms);
        }
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let on = self.connected && self.view.is_some();
        let mut v: Vec<El<NasHit, NasField>> = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let st = self.shown();

        // ---- system
        let card = Rect::new(x, y, cw, s(132));
        v.push(El::Card(card));
        let (state, tone) = match st.map(|s| &s.link) {
            None => (tr(l, "載入中…", "Loading…").to_string(), Tone::Muted),
            Some(NasLink::Off) => (
                tr(
                    l,
                    "未啟用：在下方填入 NAS 的網址與帳號",
                    "Off: enter the NAS address and account below",
                )
                .into(),
                Tone::Muted,
            ),
            Some(NasLink::Connecting) => (tr(l, "連線中…", "Connecting…").into(), Tone::Caution),
            Some(NasLink::Failed(e)) => (format!("{}{e}", tr(l, "無法讀取：", "Cannot read: ")), Tone::Err),
            Some(NasLink::Connected) => {
                let bad = st.is_some_and(|s| s.disks.iter().any(|d| !d.healthy()));
                if bad {
                    (tr(l, "有硬碟狀態異常", "A disk needs attention").into(), Tone::Err)
                } else {
                    (tr(l, "正常", "Healthy").into(), Tone::Ok)
                }
            }
        };
        let sys = st.and_then(|s| s.system.clone()).unwrap_or_default();
        let title = if sys.model.is_empty() {
            "NAS".to_string()
        } else {
            format!("{} · {}", sys.model, sys.hostname)
        };
        v.push(El::Text(
            Rect::new(card.x + pad, card.y + s(12), cw - s(200), s(26)),
            title,
            Font::Section,
            Tone::Primary,
        ));
        let enabled_saved = self.view.as_ref().is_some_and(|v| v.config.enabled);
        v.push(El::Icon(
            Rect::new(card.right() - pad - s(32) + s(6), card.y + s(10), s(32), s(32)),
            NasHit::Refresh,
            crate::form::REFRESH,
            tr(l, "重新讀取", "Read again").into(),
            on && enabled_saved,
        ));
        v.push(El::Text(
            Rect::new(card.x + pad, card.y + s(40), cw - 2 * pad, s(20)),
            state,
            Font::Caption,
            tone,
        ));
        let f0 = |x: Option<f64>, u: &str| x.map(|v| format!("{v:.0}{u}")).unwrap_or_else(|| "—".into());
        let mem = match (sys.mem_total_mb, sys.mem_free_mb) {
            (Some(t), Some(fr)) if t > 0.0 => format!("{:.0} %", (t - fr) / t * 100.0),
            _ => "—".into(),
        };
        let metrics = [
            (
                tr(l, "韌體", "Firmware"),
                if sys.firmware.is_empty() {
                    "—".into()
                } else {
                    sys.firmware.clone()
                },
            ),
            (
                tr(l, "運作時間", "Uptime"),
                sys.uptime_secs.map(|u| duration(l, u)).unwrap_or_else(|| "—".into()),
            ),
            ("CPU", f0(sys.cpu_percent, " %")),
            (tr(l, "記憶體", "Memory"), mem),
            (tr(l, "CPU 溫度", "CPU temp"), f0(sys.cpu_temp_c, " °C")),
            (tr(l, "系統溫度", "System temp"), f0(sys.sys_temp_c, " °C")),
        ];
        let colw = (cw - 2 * pad) / 6;
        for (i, (name, value)) in metrics.into_iter().enumerate() {
            let mx = card.x + pad + i as i32 * colw;
            v.push(El::Text(
                Rect::new(mx, card.y + s(70), colw - s(8), s(18)),
                name.into(),
                Font::Caption,
                Tone::Secondary,
            ));
            v.push(El::Text(
                Rect::new(mx, card.y + s(90), colw - s(8), s(26)),
                value,
                Font::BodyStrong,
                Tone::Primary,
            ));
        }
        y = card.bottom() + s(m::CARD_GAP);

        // ---- disks: one expander per disk (header: bay, model, health, temperature, chevron)
        v.push(El::Text(
            Rect::new(x, y, cw, s(22)),
            tr(l, "硬碟", "Disks").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        y += s(30);
        let disks = st.map(|s| s.disks.clone()).unwrap_or_default();
        if disks.is_empty() {
            v.push(El::Text(
                Rect::new(x, y, cw, s(20)),
                tr(l, "沒有資料。", "No data.").into(),
                Font::Caption,
                Tone::Muted,
            ));
            y += s(28);
        }
        let warn = self.view.as_ref().map(|v| v.config.disk_temp_warn).unwrap_or(55) as f64;
        for (di, d) in disks.iter().enumerate() {
            let open = self.open.contains(&d.slot);
            let has_more = !d.details.is_empty() || !d.smart.is_empty();
            let ci = begin_card(&mut v, x, y, cw);
            let head = Rect::new(x, y, cw, s(56));
            v.push(El::Row(head, NasHit::Disk(di), has_more));
            let hot = d.temp_c.is_some_and(|t| t >= warn);
            let right = x + cw - pad - s(30);
            let temp_w = s(70);
            let health_w = s(90);
            let name_w = s(80);
            v.push(El::Text(
                Rect::new(x + pad, y + s(17), name_w, s(22)),
                format!("{} {}", tr(l, "硬碟", "Disk"), d.slot),
                Font::BodyStrong,
                Tone::Primary,
            ));
            v.push(El::Text(
                Rect::new(
                    x + pad + name_w,
                    y + s(18),
                    (right - temp_w - health_w - s(16)) - (x + pad + name_w),
                    s(20),
                ),
                format!("{} · {} · {}", d.model, d.capacity, d.serial),
                Font::Body,
                Tone::Secondary,
            ));
            v.push(El::Right(
                Rect::new(right - temp_w - health_w, y + s(17), health_w, s(22)),
                if d.health.is_empty() {
                    "—".into()
                } else {
                    d.health.clone()
                },
                Font::BodyStrong,
                if d.healthy() { Tone::Ok } else { Tone::Err },
            ));
            v.push(El::Right(
                Rect::new(right - temp_w, y + s(17), temp_w, s(22)),
                d.temp_c.map(|t| format!("{t:.0} °C")).unwrap_or_else(|| "—".into()),
                Font::BodyStrong,
                if hot { Tone::Caution } else { Tone::Primary },
            ));
            if has_more {
                v.push(El::Glyph(
                    Rect::new(x + cw - pad - s(22), y + s(17), s(22), s(22)),
                    if open { CHEVRON_UP } else { CHEVRON_DOWN },
                    10,
                    Tone::Secondary,
                ));
            }
            let mut cy = y + s(56);
            if open {
                cy = seam(&mut v, x, cy, cw, dpi);
                let details: Vec<(String, String)> = d.details.iter().map(|(k, v)| disk_detail(k, v, l)).collect();
                let rows = details.len().div_ceil(2).max(1);
                let half = (cw - 2 * pad - s(32)) / 2;
                let lw = (half * 45 / 100).max(s(120));
                for (i, (k, val)) in details.iter().enumerate() {
                    let col = (i / rows) as i32;
                    let row = (i % rows) as i32;
                    let rx = x + pad + s(16) + col * half;
                    let ry = cy + s(12) + row * s(26);
                    v.push(El::Text(
                        Rect::new(rx, ry, lw - s(8), s(20)),
                        k.clone(),
                        Font::Caption,
                        Tone::Secondary,
                    ));
                    v.push(El::Text(
                        Rect::new(rx + lw, ry, half - lw - s(8), s(20)),
                        val.clone(),
                        Font::Caption,
                        Tone::Primary,
                    ));
                }
                cy += s(24) + rows as i32 * s(26);
                if !d.smart.is_empty() {
                    cy = seam(&mut v, x, cy, cw, dpi);
                    let mut ry = cy + s(12);
                    let cols = [
                        ("ID", 0, s(40)),
                        (tr(l, "屬性", "Attribute"), s(40), s(260)),
                        (tr(l, "目前", "Value"), s(300), s(70)),
                        (tr(l, "最差", "Worst"), s(370), s(70)),
                        (tr(l, "門檻", "Thresh"), s(440), s(70)),
                        (tr(l, "原始值", "Raw"), s(510), s(140)),
                        (tr(l, "狀態", "Status"), s(650), s(100)),
                    ];
                    for (name, off, w) in cols {
                        v.push(El::Text(
                            Rect::new(x + pad + s(16) + off, ry, w, s(20)),
                            name.into(),
                            Font::Caption,
                            Tone::Secondary,
                        ));
                    }
                    ry += s(24);
                    for a in &d.smart {
                        let ok = a.status.is_empty()
                            || a.status.eq_ignore_ascii_case("good")
                            || a.status.eq_ignore_ascii_case("ok");
                        let vals = [&a.id, &a.name, &a.value, &a.worst, &a.threshold, &a.raw, &a.status];
                        for (i, (_, off, w)) in cols.iter().enumerate() {
                            v.push(El::Text(
                                Rect::new(x + pad + s(16) + off, ry, *w - s(6), s(20)),
                                vals[i].clone(),
                                Font::Caption,
                                if i == 6 && !ok { Tone::Err } else { Tone::Primary },
                            ));
                        }
                        ry += s(22);
                    }
                    cy = ry + s(12);
                }
            }
            y = end_card(&mut v, ci, cy) + s(4);
        }
        y += s(m::CARD_GAP);

        // ---- volumes
        v.push(El::Text(
            Rect::new(x, y, cw, s(22)),
            tr(l, "儲存區", "Volumes").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        y += s(30);
        let vols = st.map(|s| s.volumes.clone()).unwrap_or_default();
        if vols.is_empty() {
            v.push(El::Text(
                Rect::new(x, y, cw, s(20)),
                tr(l, "沒有資料。", "No data.").into(),
                Font::Caption,
                Tone::Muted,
            ));
            y += s(28);
        }
        for vol in &vols {
            let card = Rect::new(x, y, cw, s(64));
            v.push(El::Card(card));
            let used = vol.used_percent();
            let limit = self.view.as_ref().map(|v| v.config.volume_warn_percent).unwrap_or(90) as f64;
            let full = used.is_some_and(|p| p >= limit);
            v.push(El::Text(
                Rect::new(card.x + pad, card.y + s(10), s(300), s(22)),
                format!("{} · {}", vol.name, vol.status),
                Font::BodyStrong,
                Tone::Primary,
            ));
            let text = match (vol.free_bytes, vol.total_bytes, used) {
                (Some(f), Some(t), Some(p)) => match l {
                    Lang::Zh => format!("已用 {p:.0}%，剩餘 {}，共 {}", human_bytes(f), human_bytes(t)),
                    Lang::En => format!("{p:.0}% used, {} free of {}", human_bytes(f), human_bytes(t)),
                    Lang::Ja => format!("使用 {p:.0}%、空き {}／全体 {}", human_bytes(f), human_bytes(t)),
                },
                _ => "—".into(),
            };
            v.push(El::Text(
                Rect::new(card.right() - pad - s(360), card.y + s(10), s(360), s(22)),
                text,
                Font::Caption,
                if full { Tone::Caution } else { Tone::Secondary },
            ));
            let bar = Rect::new(card.x + pad, card.y + s(40), cw - 2 * pad, s(8));
            v.push(El::Fill(bar, Tone::Muted, 0.25));
            if let Some(p) = used {
                let w = (bar.w as f64 * p / 100.0) as i32;
                v.push(El::Fill(
                    Rect::new(bar.x, bar.y, w.max(1), bar.h),
                    if full { Tone::Caution } else { Tone::Accent },
                    1.0,
                ));
            }
            y = card.bottom() + s(4);
        }
        y += s(m::CARD_GAP);

        // ---- further facts: network, firmware update…
        for sec in st.map(|s| s.sections.clone()).unwrap_or_default() {
            let ci = begin_card(&mut v, x, y, cw);
            let top = y;
            let hy = card_header(&mut v, x, y, cw, &sec.title, None, dpi);
            if sec.title == "韌體更新" {
                let latest = sec.items.iter().any(|(_, v)| v == "已是最新版本");
                let label = tr(l, "立即更新", "Update now");
                let w = bw(ms, label, dpi);
                v.push(El::Button(
                    Rect::new(x + cw - pad - w, header_mid(top, hy) - s(15), w, s(30)),
                    NasHit::OpenQts,
                    label.into(),
                    !latest,
                    on && !latest,
                ));
            }
            y = seam(&mut v, x, hy, cw, dpi);
            // Long values (network ports) get one column.
            let one = sec.items.iter().any(|(_, v)| v.chars().count() > 22);
            let cols = if one { 1 } else { 2 };
            let rows = sec.items.len().div_ceil(cols).max(1) as i32;
            let colw = (cw - 2 * pad) / cols as i32;
            let lw = if one {
                label_w(cw)
            } else {
                (colw * 45 / 100).max(s(120))
            };
            for (i, (k, val)) in sec.items.iter().enumerate() {
                let col = i as i32 / rows;
                let row = i as i32 % rows;
                let rx = x + pad + col * colw;
                let ry = y + s(12) + row * s(26);
                v.push(El::Text(
                    Rect::new(rx, ry, lw - s(8), s(20)),
                    k.clone(),
                    Font::Body,
                    Tone::Secondary,
                ));
                v.push(El::Text(
                    Rect::new(rx + lw, ry, colw - lw - s(8), s(20)),
                    val.clone(),
                    Font::Body,
                    Tone::Primary,
                ));
            }
            y = end_card(&mut v, ci, y + s(20) + rows * s(26)) + s(m::CARD_GAP);
        }

        (v, y + s(24))
    }
}

impl NasPage {
    fn build_settings(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Built<NasHit, NasField> {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let on = self.connected && self.view.is_some();
        let mut v: Vec<El<NasHit, NasField>> = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        // ---- settings
        let saved = self.view.as_ref().map(|v| v.config.clone()).unwrap_or_default();
        let status = self.view.as_ref().map(|v| v.status.clone()).unwrap_or_default();
        let editing = self.editing;
        let gap = s(m::CARD_GAP).max(s(12));
        let edit_label = tr(l, "編輯", "Edit");
        let ew = bw(ms, edit_label, dpi);

        // Connection card: switch in the header, settings below.
        let ci = begin_card(&mut v, x, y, cw);
        let top = y;
        let (link, ltone) = match &status.link {
            NasLink::Connected => (format!("{}{}", tr(l, "已連線：", "Connected: "), saved.url), Tone::Ok),
            NasLink::Connecting => (tr(l, "連線中…", "Connecting…").into(), Tone::Caution),
            NasLink::Failed(e) => (format!("{}{e}", tr(l, "無法讀取：", "Cannot read: ")), Tone::Err),
            NasLink::Off => (tr(l, "未啟用", "Off").into(), Tone::Muted),
        };
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "NAS 連線", "NAS connection"),
            Some((link, ltone)),
            dpi,
        );
        v.push(El::Toggle(
            Rect::new(x + cw - pad - s(40), header_mid(top, hy) - s(10), s(40), s(20)),
            NasHit::Enabled,
            saved.enabled,
            on && !self.busy,
        ));
        y = seam(&mut v, x, hy, cw, dpi);
        let set = |b: bool| {
            if b {
                tr(l, "已設定", "Set")
            } else {
                tr(l, "未設定", "Not set")
            }
        };
        let rows = [
            (
                tr(l, "網址", "Address").to_string(),
                if saved.url.is_empty() {
                    set(false).into()
                } else {
                    saved.url.clone()
                },
                Tone::Primary,
            ),
            (
                tr(l, "帳號", "User").to_string(),
                set(status.username_set).into(),
                Tone::Primary,
            ),
            (
                tr(l, "密碼", "Password").to_string(),
                set(status.password_set).into(),
                Tone::Primary,
            ),
            (
                tr(l, "HTTPS 憑證", "HTTPS certificate").to_string(),
                if saved.verify_tls {
                    tr(l, "驗證", "Checked")
                } else {
                    tr(l, "不驗證", "Not checked")
                }
                .into(),
                Tone::Primary,
            ),
            (
                tr(l, "更新間隔", "Interval").to_string(),
                match l {
                    Lang::Zh => format!("{} 分鐘", saved.poll_minutes),
                    Lang::En => format!("{} min", saved.poll_minutes),
                    Lang::Ja => format!("{} 分", saved.poll_minutes),
                },
                Tone::Primary,
            ),
        ];
        let ry = value_rows(&mut v, x, y, cw, &rows, dpi);
        v.push(El::Button(
            Rect::new(x + cw - pad - ew, y + s(8), ew, s(30)),
            NasHit::Edit(NasSect::Conn),
            edit_label.into(),
            false,
            on && editing.is_none(),
        ));
        y = end_card(&mut v, ci, ry + s(6));
        y += gap;

        // Alerts card.
        let ci = begin_card(&mut v, x, y, cw);
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "通知門檻", "Alert thresholds"),
            Some((
                tr(
                    l,
                    "超過時發出通知（恢復後再超過才會再通知）",
                    "A notification when exceeded (again only after it recovers)",
                )
                .into(),
                Tone::Secondary,
            )),
            dpi,
        );
        y = seam(&mut v, x, hy, cw, dpi);
        let rows = [
            (
                tr(l, "硬碟溫度", "Disk temperature").to_string(),
                format!("{} °C", saved.disk_temp_warn),
                Tone::Primary,
            ),
            (
                tr(l, "儲存區使用率", "Volume usage").to_string(),
                format!("{} %", saved.volume_warn_percent),
                Tone::Primary,
            ),
        ];
        let ry = value_rows(&mut v, x, y, cw, &rows, dpi);
        v.push(El::Button(
            Rect::new(x + cw - pad - ew, y + s(8), ew, s(30)),
            NasHit::Edit(NasSect::Alerts),
            edit_label.into(),
            false,
            on && editing.is_none(),
        ));
        y = end_card(&mut v, ci, ry + s(6));
        if editing.is_none() {
            let note = if self.busy {
                Some((tr(l, "儲存中…", "Saving…").to_string(), Tone::Caution))
            } else {
                match &self.result {
                    Some(Err(e)) => Some((e.clone(), Tone::Err)),
                    _ => None,
                }
            };
            if let Some((t, tone)) = note {
                v.push(El::Text(Rect::new(x, y + s(8), cw, s(20)), t, Font::Caption, tone));
                y += s(30);
            }
        }
        (v, y + s(24))
    }

    /// The card being edited, as a dialog (doc §10).
    fn edit_dialog(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<NasHit, NasField>>> {
        let sect = self.editing?;
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let pad = s(m::CARD_PAD);
        let on = self.connected && self.view.is_some();
        let status = self.view.as_ref().map(|v| v.status.clone()).unwrap_or_default();
        let mut v: Vec<El<NasHit, NasField>> = Vec::new();
        let title = match sect {
            NasSect::Conn => tr(l, "NAS 連線", "NAS connection"),
            NasSect::Alerts => tr(l, "通知門檻", "Alert thresholds"),
        };
        let (dlg, y) = begin_dialog(&mut v, panel, s(720), title, dpi);
        let (x, cw) = (dlg.x, dlg.w);
        let y = y - s(14);
        let bottom;
        match sect {
            NasSect::Conn => {
                let mut ry = y + s(14);
                let url = field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "網址（QTS 管理介面）", "Address (QTS web interface)"),
                    NasField::Url,
                    "http://192.168.137.92:8080",
                    s(300),
                    dpi,
                );
                let direct = self.view.as_ref().and_then(|v| v.reservations.first()).is_some();
                let label = tr(l, "使用直連 NAS 位址", "Use the direct-link NAS");
                v.push(El::Button(
                    Rect::new(url.right() + s(8), ry, bw(ms, label, dpi), s(32)),
                    NasHit::UseDirect,
                    label.into(),
                    false,
                    on && direct,
                ));
                ry += s(44);
                let (user_set, pw_set) = self.stored();
                let moved = self.url_changed() && (status.username_set || status.password_set);
                let user_label = if user_set {
                    tr(l, "帳號（已設定；留空＝不變更）", "User (set; empty = keep)")
                } else if moved {
                    tr(l, "帳號（請重新輸入）", "User (enter it again)")
                } else {
                    tr(l, "帳號（加密保存）", "User (stored encrypted)")
                };
                field_row(&mut v, x, ry, cw, user_label, NasField::User, "", s(220), dpi);
                ry += s(44);
                let pw_label = if pw_set {
                    tr(l, "密碼（已設定；留空＝不變更）", "Password (set; empty = keep)")
                } else if moved {
                    tr(l, "密碼（請重新輸入）", "Password (enter it again)")
                } else {
                    tr(l, "密碼（加密保存）", "Password (stored encrypted)")
                };
                field_row(&mut v, x, ry, cw, pw_label, NasField::Password, "", s(220), dpi);
                ry += s(44);
                let tx = row_label(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "驗證 HTTPS 憑證", "Check the HTTPS certificate"),
                    dpi,
                );
                // Only https has a certificate: the switch is off and disabled for http.
                let https = self.https();
                v.push(El::Toggle(
                    Rect::new(tx, ry + s(6), s(40), s(20)),
                    NasHit::Verify,
                    self.verify && https,
                    on && https,
                ));
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "更新間隔（分鐘）", "Every (minutes)"),
                    NasField::Poll,
                    "5",
                    s(100),
                    dpi,
                );
                ry += s(44);
                v.push(El::Text(
                Rect::new(x + pad, ry, cw - 2 * pad, s(20)),
                tr(
                    l,
                    "建議在 NAS 建立只用於讀取狀態的帳號（QTS 需管理員群組才能讀硬碟資料）；不支援兩步驟驗證。",
                    "Use a dedicated account (QTS needs the administrators group for disk data); 2-step verification is not supported.",
                )
                .into(),
                Font::Caption,
                Tone::Muted,
            ));
                ry += s(30);
                let label = tr(l, "測試", "Test");
                let tw = bw(ms, label, dpi);
                v.push(El::Button(
                    Rect::new(x + pad, ry, tw, s(30)),
                    NasHit::Test,
                    label.into(),
                    false,
                    on && !self.working,
                ));
                let (note, tone) = if self.working {
                    (
                        tr(l, "登入與讀取中…", "Logging in and reading…").to_string(),
                        Tone::Caution,
                    )
                } else {
                    match &self.test {
                        Some(Ok(t)) => (
                            format!(
                                "{}{}，{} {}，{} {}",
                                tr(l, "成功：", "OK: "),
                                t.system.as_ref().map(|s| s.model.clone()).unwrap_or_default(),
                                t.disks.len(),
                                tr(l, "顆硬碟", "disks"),
                                t.volumes.len(),
                                tr(l, "個儲存區", "volumes")
                            ),
                            Tone::Ok,
                        ),
                        Some(Err(e)) => (e.clone(), Tone::Err),
                        None => (String::new(), Tone::Muted),
                    }
                };
                v.push(El::Text(
                    Rect::new(x + pad + tw + s(10), ry + s(5), cw - 2 * pad - tw - s(10), s(20)),
                    note,
                    Font::Caption,
                    tone,
                ));
                ry += s(44);
                ry = self.save_row(&mut v, x, ry, cw, dpi, ms);
                bottom = ry;
            }
            NasSect::Alerts => {
                let mut ry = y + s(14);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "硬碟溫度（°C）", "Disk temperature (°C)"),
                    NasField::DiskTemp,
                    "55",
                    s(100),
                    dpi,
                );
                ry += s(44);
                field_row(
                    &mut v,
                    x,
                    ry,
                    cw,
                    tr(l, "儲存區使用率（%）", "Volume usage (%)"),
                    NasField::VolumeWarn,
                    "90",
                    s(100),
                    dpi,
                );
                ry += s(44);
                ry = self.save_row(&mut v, x, ry, cw, dpi, ms);
                bottom = ry;
            }
        }
        let _ = (pad, on, &status);
        end_dialog(&mut v, panel, bottom, dpi);
        Some(v)
    }

    /// Save / Cancel at the bottom of an open card, with the result; returns the y below.
    fn save_row(&self, v: &mut Vec<El<NasHit, NasField>>, x: i32, y: i32, cw: i32, dpi: u32, ms: &dyn Measure) -> i32 {
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let pad = s(m::CARD_PAD);
        let on = self.connected && self.view.is_some();
        let save = tr(l, "儲存", "Save");
        let cancel = tr(l, "取消", "Cancel");
        // Save and Cancel centred under the content (doc §10).
        let cwid = bw(ms, cancel, dpi).max(s(100));
        let sw = nlm_fluent::widgets::admin_button_width(save, dpi, ms).max(s(100));
        let save_r = Rect::new(x + (cw - sw - s(8) - cwid) / 2, y, sw, s(32));
        let cancel_r = Rect::new(save_r.right() + s(8), y, cwid, s(32));
        v.push(El::Admin(save_r, NasHit::Save, save.into(), on && !self.busy));
        v.push(El::Button(cancel_r, NasHit::Cancel, cancel.into(), false, !self.busy));
        let (note, tone) = if self.busy {
            (tr(l, "儲存中…", "Saving…").to_string(), Tone::Caution)
        } else {
            match (&self.result, self.current()) {
                (_, Err(e)) => (e, Tone::Err),
                (Some(Err(e)), _) => (e.clone(), Tone::Err),
                _ => (String::new(), Tone::Muted),
            }
        };
        v.push(El::Text(
            Rect::new(x + pad, y + s(6), (save_r.x - x - pad - s(8)).max(0), s(20)),
            note,
            Font::Caption,
            tone,
        ));
        y + s(32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::config::Reservation;
    use nlm_core::nas::{NasDisk, NasSystem, NasVolume};
    use nlm_fluent::frame::{ApproxMeasure, Frame};
    use nlm_fluent::theme::Theme;

    #[test]
    fn shows_status_and_applies() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = NasPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Nas(Box::new(NasView {
            config: NasConfig::default(),
            status: NasStatus {
                link: NasLink::Connected,
                system: Some(NasSystem {
                    model: "TS-453B".into(),
                    ..Default::default()
                }),
                disks: vec![NasDisk {
                    slot: "1".into(),
                    health: "Warning".into(),
                    temp_c: Some(60.0),
                    ..Default::default()
                }],
                volumes: vec![NasVolume {
                    name: "DataVol1".into(),
                    total_bytes: Some(100),
                    free_bytes: Some(5),
                    ..Default::default()
                }],
                ..Default::default()
            },
            reservations: vec![Reservation {
                mac: "00:08:9b:00:00:01".into(),
                ip: "192.168.137.92".parse().unwrap(),
                label: "NAS".into(),
            }],
        })));
        let (els, _) = p.build(panel, 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Text(_, t, _, Tone::Err) if t.contains("異常"))));
        // The switch without an account opens the card instead of saving.
        p.click(NasHit::Enabled);
        assert_eq!(p.editing, Some(NasSect::Conn));
        p.click(NasHit::UseDirect);
        assert_eq!(p.form.text(NasField::Url), "http://192.168.137.92:8080");
        p.form.refresh(NasField::Password, "pw");
        // No user name stored and none typed: refused.
        p.click(NasHit::Save);
        assert!(matches!(p.result, Some(Err(_))));
        p.form.refresh(NasField::User, "admin");
        p.click(NasHit::Save);
        match p.cmds.last().cloned() {
            Some(UiCommand::ApplyConfig(c)) => match *c {
                ConfigChange::Nas {
                    nas,
                    username,
                    password,
                } => {
                    assert!(nas.enabled && nas.url == "http://192.168.137.92:8080");
                    assert_eq!(username, Some(Some("admin".into())));
                    assert_eq!(password, Some(Some("pw".into())));
                }
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
        p.apply(UiEvent::NetworkApplied(Ok(vec![])));
        assert_eq!(p.editing, None);
        assert_eq!(
            disk_detail("LastTestType", "1", Lang::Zh),
            ("上次 SMART 測試類型".to_string(), "快速測試".to_string())
        );
        let t = Theme::new(false, nlm_fluent::theme::Accent::default());
        let mut f = Frame::default();
        p.page_paint(&mut f, panel, 96, &t, &m, None, None);
    }
}
