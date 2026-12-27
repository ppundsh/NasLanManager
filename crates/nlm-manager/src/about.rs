//! About page: version, licence, and updates (M6): a daily check, and "download and install"
//! (the service checks the release's minisign signature and maintainer approval against keys
//! built into the program; the installer starts through UAC).

use crate::bridge::{Asked, ConfigChange, Origin, UiCommand, UiEvent};
use crate::form::{
    begin_card, begin_dialog, bw, card_header, end_card, end_dialog, fold_begin, fold_end, header_mid, read_error_row,
    seam, El, Form, FormPage, Reading, Tone,
};
use crate::text::{tr, Lang};
use nlm_core::update::{UpdateConfig, UpdateInfo};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AboutField {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AboutHit {
    /// Read the settings again (after a failed read).
    Reload,
    Daily,
    Check,
    Install,
    /// Expand / collapse the software bill of materials.
    ToggleSbom,
    /// Save the SBOM as CycloneDX JSON in Downloads.
    ExportSbom,
    /// The release page of the newest version (or the releases list).
    ReleaseNotes,
    /// Opens the licence dialog.
    ViewLicense,
    /// In the licence dialog: the full GPL text on gnu.org.
    FullLicense,
    /// In the licence dialog: the source code repository.
    Source,
    CloseLicense,
}

/// The notice of the files ported from WinNUT-Client-RS (crates/nlm-nut/LICENSE-MIT).
const WINNUT_MIT: &str = include_str!("../../nlm-nut/LICENSE-MIT");

/// Width of a flat text button (doc §6.5: text + 20, at least 54).
fn flat_w(ms: &dyn Measure, label: &str, dpi: u32) -> i32 {
    (ms.text_width(label, Font::Body) + scale(20, dpi)).max(scale(54, dpi))
}

pub struct AboutPage {
    lang: Lang,
    saved: Option<UpdateConfig>,
    daily: bool,
    form: Form<AboutField>,
    info: Option<Result<UpdateInfo, String>>,
    checking: bool,
    installing: bool,
    installed: Option<Result<String, String>>,
    busy: bool,
    /// Reading the settings: what saves them waits for it.
    reading: Reading,
    result: Option<Result<Vec<String>, String>>,
    pub connected: bool,
    pub cmds: Vec<UiCommand>,
    sbom_open: bool,
    exported: Option<Result<String, String>>,
    license_open: bool,
}

/// Saves the CycloneDX SBOM in the user's Downloads folder (or the temp folder).
fn export_sbom() -> Result<String, String> {
    let dir = std::env::var_os("USERPROFILE")
        .map(|h| std::path::PathBuf::from(h).join("Downloads"))
        .filter(|d| d.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("NasLanManager-{}-sbom.cdx.json", env!("CARGO_PKG_VERSION")));
    std::fs::write(&path, nlm_core::sbom::cyclonedx(env!("CARGO_PKG_VERSION"))).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

impl AboutPage {
    pub fn new(lang: Lang) -> Self {
        let form = Form::default();
        Self {
            lang,
            saved: None,
            daily: true,
            form,
            info: None,
            checking: false,
            installing: false,
            installed: None,
            busy: false,
            reading: Reading::default(),
            result: None,
            connected: false,
            cmds: Vec::new(),
            sbom_open: false,
            exported: None,
            license_open: false,
        }
    }

    pub fn load(&mut self) {
        self.reading.ask();
        self.cmds.push(UiCommand::LoadUpdates);
    }

    fn current(&self) -> UpdateConfig {
        UpdateConfig { daily: self.daily }
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Updates(c) => {
                if !self.busy {
                    self.daily = c.daily;
                }
                self.saved = Some(c);
                self.reading.done(self.form.now());
            }
            UiEvent::UpdateChecked(r) => {
                self.checking = false;
                self.info = Some(r);
            }
            UiEvent::UpdateInstalled(r) => {
                self.installing = false;
                self.installed = Some(r);
            }
            UiEvent::NetworkApplied(o, r) if o == Origin::About && self.busy => {
                self.busy = false;
                // Not saved: the switch goes back to what the service has.
                if let (Err(_), Some(s)) = (&r, &self.saved) {
                    self.daily = s.daily;
                }
                self.result = Some(r);
                self.load();
            }
            // Only what this page shows ends with an error: reading its settings. A save and
            // the rest have an answer of their own on every path (this never ends them).
            UiEvent::Error(Asked::Updates, e) => self.reading.fail(&e, self.form.now()),
            _ => {}
        }
    }
}

impl FormPage for AboutPage {
    type H = AboutHit;
    type F = AboutField;

    fn form(&self) -> &Form<AboutField> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<AboutField> {
        &mut self.form
    }

    fn order(&self) -> Vec<AboutField> {
        Vec::new()
    }

    fn click(&mut self, h: AboutHit) {
        match h {
            AboutHit::Reload => {
                if self.reading.can_retry() {
                    self.load();
                }
            }
            AboutHit::ToggleSbom => self.sbom_open = !self.sbom_open,
            AboutHit::ExportSbom => self.exported = Some(export_sbom()),
            AboutHit::ReleaseNotes => {
                let url = match &self.info {
                    Some(Ok(i)) if i.newer && i.page.starts_with("https://github.com/") => i.page.clone(),
                    _ => nlm_core::update::RELEASES_PAGE.to_string(),
                };
                self.cmds.push(UiCommand::OpenUrl(url));
            }
            AboutHit::ViewLicense => self.license_open = true,
            AboutHit::CloseLicense => self.license_open = false,
            AboutHit::FullLicense => self
                .cmds
                .push(UiCommand::OpenUrl("https://www.gnu.org/licenses/gpl-3.0.html".into())),
            AboutHit::Source => self.cmds.push(UiCommand::OpenUrl(format!(
                "https://github.com/{}",
                nlm_core::update::REPO
            ))),
            // A switch is saved right away (Windows settings style).
            // Only from a setting that is up to date; otherwise it does not move either.
            AboutHit::Daily if self.busy || self.saved.is_none() || !self.reading.settled() => {}
            AboutHit::Daily => {
                self.daily = !self.daily;
                let c = self.current();
                match c.issue() {
                    Some(e) => self.result = Some(Err(e.into())),
                    None => {
                        self.busy = true;
                        self.result = None;
                        self.cmds.push(UiCommand::ApplyConfig(
                            Origin::About,
                            Box::new(ConfigChange::Updates(c)),
                        ));
                    }
                }
            }
            AboutHit::Check => {
                self.checking = true;
                self.info = None;
                self.cmds.push(UiCommand::CheckUpdate);
            }
            AboutHit::Install => {
                self.installing = true;
                self.installed = None;
                self.cmds.push(UiCommand::InstallUpdate);
            }
        }
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<AboutHit, AboutField>>, i32) {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let gap = s(m::CARD_GAP);
        let on = self.connected && self.saved.is_some();
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let failed = self.reading.error().is_some();
        let now = self.form.now();
        let state = (&self.reading, self.connected);
        y = read_error_row(&mut v, (x, y, cw), state, AboutHit::Reload, l, now, dpi, ms);
        y += self.reading.notice.part(gap, now);

        // ---- 1. Program updates (doc §7.6): version, the daily switch, state, flat buttons.
        let ci = begin_card(&mut v, x, y, cw);
        let version = format!(
            "NasLanManager {}（{}）",
            env!("CARGO_PKG_VERSION"),
            nlm_core::update::arch()
        );
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "程式更新", "Updates"),
            Some((version, Tone::Secondary)),
            dpi,
        );
        let mut ry = seam(&mut v, x, hy, cw, dpi) + s(4);
        // The switch row: label left, switch 30 from the right edge (doc §6.1).
        v.push(El::Text(
            Rect::new(x + pad, ry + s(4), cw - 2 * pad - s(80), s(22)),
            tr(l, "每天檢查並通知新版本", "Check daily and notify").into(),
            Font::Body,
            Tone::Primary,
        ));
        // Never read: no switch, rather than one at its default.
        if !failed || self.saved.is_some() {
            v.push(El::Toggle(
                Rect::new(x + cw - s(30) - s(40), ry + s(5), s(40), s(20)),
                AboutHit::Daily,
                self.daily,
                on && !failed,
            ));
        }
        ry += s(34);
        let signed = nlm_core::update::signing_configured();
        let (text, tone) = self.update_state(signed);
        if !text.is_empty() {
            let lines = crate::form::para_lines(ms, &text, Font::Caption, cw - 2 * pad);
            v.push(El::Para(
                Rect::new(x + pad, ry, cw - 2 * pad, lines * s(20)),
                text,
                Font::Caption,
                tone,
            ));
            ry += lines * s(20) + s(6);
        }
        let newer = matches!(&self.info, Some(Ok(i)) if i.newer && (i.approved || !i.approval_required));
        let mut bx = x + pad - s(10);
        for (hit, label, enabled) in [
            (
                AboutHit::Check,
                tr(l, "立即檢查", "Check now"),
                on && signed && !self.checking,
            ),
            (
                AboutHit::Install,
                tr(l, "下載、驗證並安裝", "Download, verify and install"),
                on && newer && !self.installing,
            ),
            (AboutHit::ReleaseNotes, tr(l, "發行說明", "Release notes"), true),
        ] {
            let w = flat_w(ms, label, dpi);
            v.push(El::Subtle(Rect::new(bx, ry, w, s(28)), hit, label.into(), enabled));
            bx += w + s(4);
        }
        let mut y = end_card(&mut v, ci, ry + s(28) + s(10)) + gap;

        // ---- 2. Licence: the title and "View licence" on one line.
        let ci = begin_card(&mut v, x, y, cw);
        v.push(El::Text(
            Rect::new(x + pad, y + s(12), cw / 2, s(22)),
            tr(l, "授權", "Licence").into(),
            Font::CardTitle,
            Tone::Primary,
        ));
        v.push(El::Text(
            Rect::new(x + pad, y + s(36), cw - 2 * pad - s(140), s(20)),
            "GPL-3.0-or-later".into(),
            Font::Caption,
            Tone::Secondary,
        ));
        let label = tr(l, "檢視授權", "View licence");
        let w = flat_w(ms, label, dpi);
        v.push(El::Subtle(
            Rect::new(x + cw - pad - w, y + s(16), w, s(28)),
            AboutHit::ViewLicense,
            label.into(),
            true,
        ));
        y = end_card(&mut v, ci, y + s(64)) + gap;

        // ---- 3. External components: code that is not ours, each with its role.
        let ci = begin_card(&mut v, x, y, cw);
        let hy = card_header(&mut v, x, y, cw, tr(l, "外部元件", "External components"), None, dpi);
        let mut ry = seam(&mut v, x, hy, cw, dpi) + s(6);
        let sb = nlm_core::sbom::sbom();
        let sqlite = sb
            .resources
            .iter()
            .find(|r| r.name.starts_with("SQLite3"))
            .map(|r| r.license.clone())
            .unwrap_or_else(|| "MIT".into());
        let rows: [(bool, String, String); 3] = [
            (
                true,
                format!("SQLite3 Multiple Ciphers · {sqlite}"),
                tr(
                    l,
                    "加密資料庫（編譯進服務）",
                    "Encrypted database (compiled into the service)",
                )
                .into(),
            ),
            (
                true,
                "WinNUT-Client-RS · MIT".into(),
                tr(
                    l,
                    "UPS（NUT）監控，移植到 nlm-nut",
                    "UPS (NUT) monitoring, ported into nlm-nut",
                )
                .into(),
            ),
            (
                false,
                "Segoe Fluent Icons / Segoe UI".into(),
                tr(
                    l,
                    "圖示與字型，由 Windows 提供（不隨附）",
                    "Icons and fonts from Windows (not shipped)",
                )
                .into(),
            ),
        ];
        for (shipped, name, role) in rows {
            v.push(El::Text(
                Rect::new(x + pad, ry, s(20), s(20)),
                if shipped { "✔" } else { "○" }.into(),
                Font::Body,
                if shipped { Tone::Ok } else { Tone::Secondary },
            ));
            v.push(El::Text(
                Rect::new(x + pad + s(24), ry, cw * 45 / 100, s(20)),
                name,
                Font::Body,
                Tone::Primary,
            ));
            v.push(El::Text(
                Rect::new(
                    x + pad + s(24) + cw * 45 / 100,
                    ry,
                    cw * 55 / 100 - 2 * pad - s(24),
                    s(20),
                ),
                role,
                Font::Caption,
                Tone::Secondary,
            ));
            ry += s(26);
        }
        y = end_card(&mut v, ci, ry + s(6)) + gap;

        // ---- 4. The package list (collapsed by default).
        let y = self.sbom_card(&mut v, x, y, cw, dpi, ms);
        (v, y + s(16))
    }

    fn modal(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<AboutHit, AboutField>>> {
        if !self.license_open {
            return None;
        }
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let mut v = Vec::new();
        let (dr, mut y) = begin_dialog(&mut v, panel, s(640), tr(l, "授權", "Licence"), dpi);
        let (x, w) = (dr.x + s(24), dr.w - s(48));
        let para = |v: &mut Vec<El<AboutHit, AboutField>>, y: &mut i32, text: String, font: Font, tone: Tone| {
            let lines = crate::form::para_lines(ms, &text, font, w);
            let lh = if font == Font::Caption { s(18) } else { s(20) };
            v.push(El::Para(Rect::new(x, *y, w, lines * lh), text, font, tone));
            *y += lines * lh + s(10);
        };
        para(
            &mut v,
            &mut y,
            format!(
                "NasLanManager {} — GNU General Public License v3.0 or later (GPL-3.0-or-later)",
                env!("CARGO_PKG_VERSION")
            ),
            Font::BodyStrong,
            Tone::Primary,
        );
        para(
            &mut v,
            &mut y,
            tr(
                l,
                "你可以自由使用、研究、修改與散布本程式。散布本程式或修改後的版本時，必須以相同授權提供完整原始碼，並保留版權與授權聲明。本程式不提供任何擔保。完整條款見安裝資料夾的 LICENSE 檔，或按「完整條款」。",
                "You may use, study, change and share this program. Whoever shares it, changed or not, must offer the complete source under the same licence and keep the copyright and licence notices. There is no warranty. The full terms are in the LICENSE file in the install folder, or open \"Full terms\".",
            )
            .into(),
            Font::Body,
            Tone::Secondary,
        );
        para(
            &mut v,
            &mut y,
            tr(
                l,
                "UPS 監控的程式碼移植自 WinNUT-Client-RS，以 MIT 授權保留其聲明：",
                "The UPS monitoring code is ported from WinNUT-Client-RS and keeps its MIT notice:",
            )
            .into(),
            Font::Body,
            Tone::Secondary,
        );
        for block in WINNUT_MIT.split("\n\n").map(|b| b.replace('\n', " ")) {
            para(&mut v, &mut y, block.trim().to_string(), Font::Caption, Tone::Secondary);
        }
        y += s(6);
        let mut bx = x - s(10);
        for (hit, label) in [
            (AboutHit::FullLicense, tr(l, "完整條款", "Full terms")),
            (AboutHit::Source, tr(l, "原始碼", "Source code")),
        ] {
            let bw = flat_w(ms, label, dpi);
            v.push(El::Subtle(Rect::new(bx, y, bw, s(28)), hit, label.into(), true));
            bx += bw + s(4);
        }
        let close = tr(l, "關閉", "Close");
        let cbw = bw(ms, close, dpi).max(s(120));
        v.push(El::Button(
            Rect::new(dr.x + dr.w - s(24) - cbw, y, cbw, s(30)),
            AboutHit::CloseLicense,
            close.into(),
            false,
            true,
        ));
        end_dialog(&mut v, panel, y + s(30), dpi);
        Some(v)
    }
}

impl AboutPage {
    /// One line of update state (doc §7.6: coloured by state); empty when there is nothing to say.
    fn update_state(&self, signed: bool) -> (String, Tone) {
        let l = self.lang;
        if self.busy {
            return (tr(l, "儲存中…", "Saving…").into(), Tone::Caution);
        }
        if self.checking {
            return (tr(l, "檢查中…", "Checking…").into(), Tone::Caution);
        }
        if self.installing {
            return (
                tr(l, "下載並驗證簽章中…", "Downloading and verifying signatures…").into(),
                Tone::Caution,
            );
        }
        if let Some(r) = &self.installed {
            return match r {
                Ok(p) => (
                    format!(
                        "{}{p}",
                        tr(
                            l,
                            "簽章驗證通過，已啟動安裝程式：",
                            "Signatures verified; installer started: "
                        )
                    ),
                    Tone::Ok,
                ),
                Err(e) => (e.clone(), Tone::Err),
            };
        }
        if let Some(Err(e)) = &self.result {
            return (e.clone(), Tone::Err);
        }
        if !signed {
            return (
                tr(
                    l,
                    "此版本未內建更新簽章金鑰：自動更新停用",
                    "This build has no update signing key: automatic updates are disabled",
                )
                .into(),
                Tone::Caution,
            );
        }
        match &self.info {
            Some(Ok(i)) if i.newer => {
                let extra = if i.approval_required && !i.approved {
                    tr(
                        l,
                        "（尚未經維護者核准，不會下載）",
                        " (not approved by the maintainer: not downloaded)",
                    )
                } else {
                    ""
                };
                let date = i.pub_date.get(..10).unwrap_or("");
                (
                    format!("{} {} {date}{extra}", tr(l, "有新版本：", "New version:"), i.latest),
                    Tone::Ok,
                )
            }
            Some(Ok(i)) => (
                format!("{} {}", tr(l, "已是最新版本", "Up to date:"), i.current),
                Tone::Secondary,
            ),
            Some(Err(e)) => (e.clone(), Tone::Err),
            None => (String::new(), Tone::Muted),
        }
    }

    /// The software bill of materials: an expander with every crate (name, version,
    /// license, origin) and the other resources, and a CycloneDX export.
    fn sbom_card(
        &self,
        v: &mut Vec<El<AboutHit, AboutField>>,
        x: i32,
        y: i32,
        cw: i32,
        dpi: u32,
        ms: &dyn Measure,
    ) -> i32 {
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let pad = s(m::CARD_PAD);
        let sb = nlm_core::sbom::sbom();
        let runtime = sb.components.iter().filter(|c| c.scope == "runtime").count();
        let build = sb.components.len() - runtime;
        let ci = begin_card(v, x, y, cw);
        let head = Rect::new(x, y, cw, s(66));
        v.push(El::Row(head, AboutHit::ToggleSbom, true));
        let status = match l {
            Lang::Zh => format!(
                "{} 個套件（執行期 {runtime}、建置 {build}）、{} 項其他資源 · {}",
                sb.components.len(),
                sb.resources.len(),
                sb.target
            ),
            Lang::En => format!(
                "{} crates ({runtime} runtime, {build} build), {} other resources · {}",
                sb.components.len(),
                sb.resources.len(),
                sb.target
            ),
            Lang::Ja => format!(
                "{} 個のクレート（実行時 {runtime}、ビルド {build}）、その他のリソース {} 件 · {}",
                sb.components.len(),
                sb.resources.len(),
                sb.target
            ),
        };
        let hy = card_header(
            v,
            x,
            y,
            cw,
            tr(l, "軟體物料清單（SBOM）", "Software bill of materials (SBOM)"),
            Some((status, Tone::Secondary)),
            dpi,
        );
        v.push(El::Chevron(
            Rect::new(x + cw - pad - s(22), header_mid(y, hy) - s(11), s(22), s(22)),
            "sbom".into(),
            self.sbom_open,
        ));
        fold_begin(v, x, hy, cw, "sbom", self.sbom_open);
        if !self.form.fold_shown("sbom", self.sbom_open) {
            fold_end(v, hy);
            return end_card(v, ci, hy) + s(m::CARD_GAP);
        }
        let mut ry = seam(v, x, hy, cw, dpi) + s(10);
        let label = tr(l, "匯出 CycloneDX JSON", "Export CycloneDX JSON");
        v.push(El::Button(
            Rect::new(x + pad, ry, bw(ms, label, dpi), s(30)),
            AboutHit::ExportSbom,
            label.into(),
            false,
            true,
        ));
        if let Some(r) = &self.exported {
            let (t, tone) = match r {
                Ok(p) => (format!("{}{p}", tr(l, "已儲存：", "Saved: ")), Tone::Ok),
                Err(e) => (e.clone(), Tone::Err),
            };
            v.push(El::Text(
                Rect::new(
                    x + pad + bw(ms, label, dpi) + s(12),
                    ry + s(6),
                    cw - 3 * pad - bw(ms, label, dpi),
                    s(20),
                ),
                t,
                Font::Caption,
                tone,
            ));
        }
        ry += s(40);
        let cols = [0, cw * 34 / 100, cw * 48 / 100, cw * 76 / 100];
        let row = |v: &mut Vec<El<AboutHit, AboutField>>, ry: i32, cells: [String; 4], tone: Tone, font: Font| {
            for (i, c) in cells.into_iter().enumerate() {
                let w = cols.get(i + 1).copied().unwrap_or(cw - 2 * pad) - cols[i] - s(8);
                v.push(El::Text(Rect::new(x + pad + cols[i], ry, w, s(20)), c, font, tone));
            }
        };
        type Keep = Box<dyn Fn(&nlm_core::sbom::Component) -> bool>;
        let groups: [(&str, Keep); 3] = [
            (
                tr(l, "本專案元件", "This project"),
                Box::new(|c| c.source == "workspace"),
            ),
            (
                tr(l, "第三方套件（編譯進程式）", "Third-party crates (compiled in)"),
                Box::new(|c| c.source != "workspace" && c.scope == "runtime"),
            ),
            (
                tr(l, "建置工具（只在編譯時使用）", "Build tools (build time only)"),
                Box::new(|c| c.source != "workspace" && c.scope != "runtime"),
            ),
        ];
        for (title, keep) in groups {
            ry = seam(v, x, ry, cw, dpi) + s(8);
            v.push(El::Text(
                Rect::new(x + pad, ry, cw - 2 * pad, s(22)),
                title.into(),
                Font::BodyStrong,
                Tone::Primary,
            ));
            ry += s(28);
            row(
                v,
                ry,
                [
                    tr(l, "名稱", "Name").into(),
                    tr(l, "版本", "Version").into(),
                    tr(l, "授權", "License").into(),
                    tr(l, "來源／用於", "Source / used by").into(),
                ],
                Tone::Muted,
                Font::Caption,
            );
            ry += s(22);
            for c in sb.components.iter().filter(|c| keep(c)) {
                let used = c
                    .used_by
                    .iter()
                    .map(|u| u.trim_start_matches("nlm-"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let origin = if used.is_empty() {
                    c.source.clone()
                } else {
                    format!("{} · {used}", c.source)
                };
                row(
                    v,
                    ry,
                    [c.name.clone(), c.version.clone(), c.license.clone(), origin],
                    Tone::Primary,
                    Font::Caption,
                );
                ry += s(22);
            }
            ry += s(6);
        }
        ry = seam(v, x, ry, cw, dpi) + s(8);
        v.push(El::Text(
            Rect::new(x + pad, ry, cw - 2 * pad, s(22)),
            tr(l, "其他資源", "Other resources").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        ry += s(28);
        for r in &sb.resources {
            row(
                v,
                ry,
                [r.name.clone(), r.version.clone(), r.license.clone(), r.source.clone()],
                Tone::Primary,
                Font::Caption,
            );
            ry += s(22);
        }
        let bottom = fold_end(v, ry + s(10));
        end_card(v, ci, bottom) + s(m::CARD_GAP)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bridge::Asked;

    #[test]
    fn sbom_expands_and_exports() {
        use nlm_fluent::frame::ApproxMeasure;
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = AboutPage::new(Lang::Zh);
        let (_, short) = p.build(panel, 96, &m);
        p.click(AboutHit::ToggleSbom);
        let (els, long) = p.build(panel, 96, &m);
        assert!(long > short + 100 * 22, "every crate is listed");
        assert!(els.iter().any(|e| matches!(e, El::Text(_, t, ..) if t == "rustls")));
        p.click(AboutHit::ExportSbom);
        let path = match &p.exported {
            Some(Ok(path)) => path.clone(),
            other => panic!("{other:?}"),
        };
        let j: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(j["bomFormat"], "CycloneDX");
        let _ = std::fs::remove_file(path);
    }

    fn texts(els: &[El<AboutHit, AboutField>]) -> Vec<String> {
        els.iter()
            .filter_map(|e| match e {
                El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    /// Doc §7.6: the update card, the licence card with "View licence", the external
    /// components and the package list (collapsed); flat buttons, no full-width buttons.
    #[test]
    fn cards_follow_the_about_layout() {
        use nlm_fluent::frame::ApproxMeasure;
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(220, 0, 920, 700);
        let mut p = AboutPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
        let (els, _) = p.build(panel, 96, &m);
        let t = texts(&els);
        for want in [
            "程式更新",
            "授權",
            "外部元件",
            "軟體物料清單（SBOM）",
            "GPL-3.0-or-later",
        ] {
            assert!(t.iter().any(|x| x.contains(want)), "{want} missing: {t:?}");
        }
        assert!(t.iter().any(|x| x.contains("SQLite3 Multiple Ciphers")));
        assert!(t.iter().any(|x| x.contains("WinNUT-Client-RS")));
        for h in [AboutHit::Check, AboutHit::ReleaseNotes, AboutHit::ViewLicense] {
            assert!(
                els.iter().any(|e| matches!(e, El::Subtle(_, x, ..) if *x == h)),
                "{h:?} is a flat button"
            );
        }
        assert!(!els.iter().any(|e| matches!(e, El::Button(..))), "no standard buttons");
        p.click(AboutHit::ReleaseNotes);
        assert!(matches!(p.cmds.last(), Some(UiCommand::OpenUrl(u)) if u.starts_with("https://github.com/")));
        // The licence dialog: the GPL terms in short and the MIT notice of the UPS code.
        assert!(p.modal(panel, 96, &m).is_none());
        p.click(AboutHit::ViewLicense);
        let dlg = p.modal(panel, 96, &m).expect("licence dialog");
        let t = texts(&dlg).join("\n");
        assert!(
            t.contains("GNU General Public License") && t.contains("MIT License"),
            "{t}"
        );
        assert!(t.contains("tatsuyakari1203"), "the MIT copyright lines are shown");
        p.click(AboutHit::FullLicense);
        assert!(matches!(p.cmds.last(), Some(UiCommand::OpenUrl(u)) if u.contains("gnu.org/licenses/gpl-3.0")));
        p.click(AboutHit::CloseLicense);
        assert!(p.modal(panel, 96, &m).is_none());
    }

    #[test]
    fn check_and_install_flow() {
        let mut p = AboutPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
        p.click(AboutHit::Check);
        assert_eq!(p.cmds.last(), Some(&UiCommand::CheckUpdate));
        p.apply(UiEvent::UpdateChecked(Ok(UpdateInfo {
            current: "0.1.0".into(),
            latest: "0.2.0".into(),
            newer: true,
            url: "https://github.com/ppundsh/NasLanManager/releases/download/v0.2.0/x.exe".into(),
            approved: true,
            approval_required: true,
            ..Default::default()
        })));
        let m = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
        let (els, _) = p.build(Rect::new(195, 0, 945, 700), 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Subtle(_, AboutHit::Install, _, true))));
        p.click(AboutHit::Install);
        assert_eq!(p.cmds.last(), Some(&UiCommand::InstallUpdate));
        // Not approved: no install button.
        p.apply(UiEvent::UpdateChecked(Ok(UpdateInfo {
            newer: true,
            approval_required: true,
            ..Default::default()
        })));
        let (els, _) = p.build(Rect::new(195, 0, 945, 700), 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Subtle(_, AboutHit::Install, _, false))));
        p.click(AboutHit::Daily);
        assert!(matches!(p.cmds.last(), Some(UiCommand::ApplyConfig(..))));
    }

    /// The settings read and a save under way.
    /// Whether `p` is waiting for the answer to a save (for the control center's tests).
    pub(crate) fn is_saving(p: &AboutPage) -> bool {
        p.busy
    }

    pub(crate) fn saving() -> AboutPage {
        let mut p = AboutPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
        p.click(AboutHit::Daily);
        assert!(p.busy);
        p
    }

    /// S10: another page's answer to its save is not this page's.
    #[test]
    fn another_pages_answer_is_not_this_pages() {
        let mut p = saving();
        for other in Origin::ALL.into_iter().filter(|o| *o != Origin::About) {
            p.apply(UiEvent::NetworkApplied(other, Err("another page".into())));
        }
        assert!(p.busy && p.result.is_none());
        p.apply(UiEvent::NetworkApplied(Origin::About, Err("已取消".into())));
        assert!(!p.busy);
        assert_eq!(p.result, Some(Err("已取消".into())));
    }

    /// I5: every save ends with its own answer, so an error arriving meanwhile is another
    /// request's: the page goes on saving and then shows what its save answered.
    #[test]
    fn an_error_is_not_the_answer_to_a_save() {
        let m = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
        let panel = Rect::new(220, 0, 920, 700);
        let mut p = saving();
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.busy && p.result.is_none());
        let t = texts(&p.build(panel, 96, &m).0);
        assert!(
            t.iter().any(|x| x == "儲存中…") && !t.iter().any(|x| x.contains("pipe")),
            "{t:?}"
        );
        p.apply(UiEvent::NetworkApplied(Origin::About, Err("已取消".into())));
        assert!(!p.busy);
        assert!(texts(&p.build(panel, 96, &m).0).iter().any(|x| x == "已取消"));
    }

    /// Checking for an update and installing one are answered by their own events, a
    /// failure included: an error of another request does not end the wait, their answer
    /// does and its reason is shown.
    #[test]
    fn a_check_and_an_install_end_with_their_own_answers() {
        let m = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
        let panel = Rect::new(220, 0, 920, 700);
        let mut p = AboutPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
        p.click(AboutHit::Check);
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.checking);
        let t = texts(&p.build(panel, 96, &m).0);
        assert!(
            t.iter().any(|x| x == "檢查中…") && !t.iter().any(|x| x.contains("pipe")),
            "{t:?}"
        );
        p.apply(UiEvent::UpdateChecked(Err("no network".into())));
        assert!(!p.checking);
        assert!(texts(&p.build(panel, 96, &m).0).iter().any(|x| x == "no network"));
        p.click(AboutHit::Install);
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.installing && p.installed.is_none());
        p.apply(UiEvent::UpdateInstalled(Err("signature mismatch".into())));
        assert!(!p.installing);
        assert!(texts(&p.build(panel, 96, &m).0)
            .iter()
            .any(|x| x == "signature mismatch"));
    }

    /// A failed read is said so with "read again"; what saves settings is greyed and does
    /// nothing until a read succeeds, and no default is shown as if it had been read.
    #[test]
    fn a_failed_read_is_shown_and_can_be_retried() {
        let m = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let texts = |els: &[El<AboutHit, AboutField>]| -> Vec<String> {
            els.iter()
                .filter_map(|e| match e {
                    El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t.clone()),
                    _ => None,
                })
                .collect()
        };
        let retry = |els: &[El<AboutHit, AboutField>]| {
            els.iter().find_map(|e| match e {
                El::Subtle(r, AboutHit::Reload, label, on) => Some((*r, label.clone(), *on)),
                _ => None,
            })
        };
        // The enabled state of everything that saves.
        let saving = |els: &[El<AboutHit, AboutField>]| -> Vec<bool> {
            els.iter()
                .filter_map(|e| match e {
                    El::Toggle(_, AboutHit::Daily, _, on) => Some(*on),
                    _ => None,
                })
                .collect()
        };
        let loads = |p: &AboutPage| p.cmds.iter().filter(|c| **c == UiCommand::LoadUpdates).count();
        let saves = |p: &AboutPage| p.cmds.iter().any(|c| matches!(c, UiCommand::ApplyConfig(..)));
        for (lang, want, button) in [
            (Lang::Zh, "無法讀取：pipe", "重新讀取"),
            (Lang::En, "Cannot read: pipe", "Read again"),
            (Lang::Ja, "読み取れません：pipe", "再読み込み"),
        ] {
            // The very first read fails.
            let mut p = AboutPage::new(lang);
            p.connected = true;
            p.load();
            p.apply(UiEvent::Error(Asked::Updates, "pi\u{202E}pe".into()));
            let els = p.build(panel, 96, &m).0;
            let shown = texts(&els);
            assert!(shown.iter().any(|t| t == want), "{shown:?}");
            assert!(!shown.iter().any(|t| t == tr(lang, "載入中…", "Loading…")));
            let (r, label, on) = retry(&els).expect("a retry button");
            assert!((label.as_str(), on) == (button, true));
            assert!(
                !els.iter().any(|e| matches!(e, El::Toggle(..))),
                "no default on a switch"
            );

            p.click(AboutHit::Daily);
            assert!(!saves(&p) && p.modal(panel, 96, &m).is_none());
            assert_eq!(
                p.page_hit(r.x + 3, r.y + 3, panel, 96, &m),
                Some(crate::form::Hit::Do(AboutHit::Reload))
            );
            p.click(AboutHit::Reload);
            p.click(AboutHit::Reload);
            assert_eq!(loads(&p), 2, "one read at a time");
            // The message stays until the answer; the button waits.
            let els = p.build(panel, 96, &m).0;
            assert!(texts(&els).iter().any(|t| t == want) && !retry(&els).unwrap().2);
            p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
            let els = p.build(panel, 96, &m).0;
            assert!(!texts(&els).iter().any(|t| t == want) && retry(&els).is_none());
            assert!(!saving(&els).is_empty() && saving(&els).iter().all(|on| *on));
            // Being read again: the same look, but nothing is saved from the old copy.
            p.load();
            assert!(saving(&p.build(panel, 96, &m).0).iter().all(|on| *on));
            p.click(AboutHit::Daily);
            assert!(!saves(&p) && p.modal(panel, 96, &m).is_none());
            // That read fails: what was read stays, what would save it is greyed.
            p.apply(UiEvent::Error(Asked::Updates, "pipe".into()));
            let els = p.build(panel, 96, &m).0;
            assert!(retry(&els).unwrap().2);
            assert!(!saving(&els).is_empty() && saving(&els).iter().all(|on| !*on));
            p.click(AboutHit::Daily);
            assert!(!saves(&p) && p.modal(panel, 96, &m).is_none());
            // Not connected: "read again" cannot be used.
            p.connected = false;
            assert!(!retry(&p.build(panel, 96, &m).0).unwrap().2);
        }
    }

    /// A read that fails while a save is under way is noted, and the save goes on.
    #[test]
    fn a_failed_read_does_not_end_a_save() {
        let mut p = saving();
        p.load();
        p.apply(UiEvent::Error(Asked::Updates, "pipe".into()));
        assert!(p.busy && p.result.is_none());
        assert_eq!(p.reading.error(), Some("pipe"));
        p.apply(UiEvent::NetworkApplied(Origin::About, Err("no".into())));
        assert!(!p.busy && p.result == Some(Err("no".into())));
    }

    /// Another page's failed read is not shown here.
    #[test]
    fn only_its_own_failed_read_is_shown() {
        let mut p = AboutPage::new(Lang::Zh);
        p.connected = true;
        p.load();
        for kind in Asked::ALL.into_iter().filter(|k| *k != Asked::Updates) {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert_eq!(p.reading.error(), None);
        p.apply(UiEvent::Error(Asked::Updates, "pipe".into()));
        assert_eq!(p.reading.error(), Some("pipe"));
    }

    /// A save that fails leaves the switch at what the service has, also when the read after
    /// it fails; a click while saving does not move it.
    #[test]
    fn the_switch_goes_back_when_a_save_fails() {
        let m = nlm_fluent::frame::ApproxMeasure { dpi: 96 };
        let shown = |p: &AboutPage| {
            let els = p.build(Rect::new(195, 0, 945, 700), 96, &m).0;
            els.iter().find_map(|e| match e {
                El::Toggle(_, AboutHit::Daily, on, _) => Some(*on),
                _ => None,
            })
        };
        let mut p = AboutPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
        p.click(AboutHit::Daily);
        assert_eq!(shown(&p), Some(false));
        p.click(AboutHit::Daily);
        assert_eq!((shown(&p), p.cmds.len()), (Some(false), 1), "one save at a time");
        p.apply(UiEvent::NetworkApplied(Origin::About, Err("no".into())));
        assert_eq!(shown(&p), Some(true));
        p.apply(UiEvent::Error(Asked::Updates, "pipe".into()));
        assert_eq!(shown(&p), Some(true));
        p.click(AboutHit::Reload);
        p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
        p.click(AboutHit::Daily);
        // Saved: as changed, before and after it is read again.
        p.apply(UiEvent::NetworkApplied(Origin::About, Ok(Vec::new())));
        assert_eq!(shown(&p), Some(false));
        p.apply(UiEvent::Updates(UpdateConfig { daily: false }));
        assert_eq!(shown(&p), Some(false));
    }

    /// The line of a failed read slides in and out, whether or not the page was read before.
    #[test]
    fn the_message_of_a_failed_read_slides() {
        for read in [true, false] {
            crate::form::notice_checks::check(
                || {
                    let mut p = AboutPage::new(Lang::Zh);
                    p.connected = true;
                    if read {
                        p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
                    }
                    p
                },
                |p, why| {
                    p.load();
                    p.apply(UiEvent::Error(Asked::Updates, why.into()));
                },
                |p| {
                    p.load();
                    p.apply(UiEvent::Updates(UpdateConfig { daily: true }));
                },
                Some(AboutHit::Reload),
            );
        }
    }
}
