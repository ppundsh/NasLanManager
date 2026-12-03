//! About page: version, licence, and updates (M6): a daily check, and "download and install"
//! (the service checks the release's minisign signature and maintainer approval against keys
//! built into the program; the installer starts through UAC).

use crate::bridge::{ConfigChange, UiCommand, UiEvent};
use crate::form::{
    begin_card, bw, card_header, end_card, header_mid, seam, El, Form, FormPage, Tone, CHEVRON_DOWN, CHEVRON_UP,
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
    Daily,
    Check,
    Install,
    /// Expand / collapse the software bill of materials.
    ToggleSbom,
    /// Save the SBOM as CycloneDX JSON in Downloads.
    ExportSbom,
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
    result: Option<Result<Vec<String>, String>>,
    pub connected: bool,
    pub cmds: Vec<UiCommand>,
    sbom_open: bool,
    exported: Option<Result<String, String>>,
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
            result: None,
            connected: false,
            cmds: Vec::new(),
            sbom_open: false,
            exported: None,
        }
    }

    pub fn load(&mut self) {
        self.cmds.push(UiCommand::LoadUpdates);
    }

    fn current(&self) -> UpdateConfig {
        UpdateConfig { daily: self.daily }
    }

    fn dirty(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| *s != self.current())
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Updates(c) => {
                if !self.dirty() {
                    self.daily = c.daily;
                }
                self.saved = Some(c);
            }
            UiEvent::UpdateChecked(r) => {
                self.checking = false;
                self.info = Some(r);
            }
            UiEvent::UpdateInstalled(r) => {
                self.installing = false;
                self.installed = Some(r);
            }
            UiEvent::NetworkApplied(r) if self.busy => {
                self.busy = false;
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
            AboutHit::ToggleSbom => self.sbom_open = !self.sbom_open,
            AboutHit::ExportSbom => self.exported = Some(export_sbom()),
            // A switch is saved right away (Windows settings style).
            AboutHit::Daily => {
                self.daily = !self.daily;
                let c = self.current();
                match c.issue() {
                    Some(e) => self.result = Some(Err(e.into())),
                    None if !self.busy => {
                        self.busy = true;
                        self.result = None;
                        self.cmds
                            .push(UiCommand::ApplyConfig(Box::new(ConfigChange::Updates(c))));
                    }
                    None => {}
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
        let on = self.connected && self.saved.is_some();
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let card = Rect::new(x, y, cw, s(110));
        v.push(El::Card(card));
        v.push(El::Text(
            Rect::new(card.x + pad, card.y + s(12), cw - 2 * pad, s(22)),
            "NasLanManager".into(),
            Font::CardTitle,
            Tone::Primary,
        ));
        let lines = [
            format!(
                "{} {}（{}）",
                tr(l, "版本", "Version"),
                env!("CARGO_PKG_VERSION"),
                nlm_core::update::arch()
            ),
            "GPL-3.0-or-later".to_string(),
        ];
        for (i, t) in lines.into_iter().enumerate() {
            v.push(El::Text(
                Rect::new(card.x + pad, card.y + s(38) + i as i32 * s(22), cw - 2 * pad, s(20)),
                t,
                Font::Caption,
                Tone::Muted,
            ));
        }
        y = card.bottom() + s(m::CARD_GAP);
        v.push(El::Text(
            Rect::new(x, y, cw, s(22)),
            tr(l, "更新", "Updates").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        y += s(30);
        let cx = x + pad;
        let signed = nlm_core::update::signing_configured();
        let mut facts = vec![(
            format!("{}{}", tr(l, "來源：", "Source: "), nlm_core::update::RELEASES_PAGE),
            Tone::Secondary,
        )];
        // Only a state that matters is shown (no description of the checks).
        if !signed {
            facts.push((
                tr(
                    l,
                    "此版本未內建更新簽章金鑰：自動更新停用",
                    "This build has no update signing key: automatic updates are disabled",
                )
                .to_string(),
                Tone::Caution,
            ));
        }
        // Facts, the daily switch, the buttons, then one line of result.
        let card = Rect::new(x, y, cw, s(12 + 8 + 44 + 44 + 22 + 14) + facts.len() as i32 * s(22));
        v.push(El::Card(card));
        let mut ry = card.y + s(12);
        for (t, tone) in facts {
            v.push(El::Text(
                Rect::new(cx, ry, card.w - 2 * pad, s(20)),
                t,
                Font::Caption,
                tone,
            ));
            ry += s(22);
        }
        ry += s(8);
        // Label beside its switch, on the same line (a Label would sit above the row).
        v.push(El::Text(
            Rect::new(cx, ry + s(5), s(290), s(22)),
            tr(l, "每天檢查並通知新版本", "Check daily and notify").into(),
            Font::Body,
            Tone::Primary,
        ));
        v.push(El::Toggle(
            Rect::new(cx + s(300), ry + s(6), s(40), s(20)),
            AboutHit::Daily,
            self.daily,
            on,
        ));
        if self.busy {
            v.push(El::Text(
                Rect::new(cx + s(360), ry + s(6), s(300), s(20)),
                tr(l, "儲存中…", "Saving…").into(),
                Font::Caption,
                Tone::Caution,
            ));
        }
        let mut ry = ry + s(44);
        let check = tr(l, "檢查更新", "Check for updates");
        let cbw = bw(ms, check, dpi);
        v.push(El::Button(
            Rect::new(cx, ry, cbw, s(32)),
            AboutHit::Check,
            check.into(),
            false,
            on && signed && !self.checking,
        ));
        let newer = matches!(&self.info, Some(Ok(i)) if i.newer && (i.approved || !i.approval_required));
        let install = tr(l, "下載、驗證並安裝", "Download, verify and install");
        v.push(El::Button(
            Rect::new(cx + cbw + s(8), ry, bw(ms, install, dpi), s(32)),
            AboutHit::Install,
            install.into(),
            true,
            on && newer && !self.installing,
        ));
        ry += s(44);
        let (text, tone) = if self.busy {
            (tr(l, "儲存中…", "Saving…").to_string(), Tone::Caution)
        } else if self.checking {
            (tr(l, "檢查中…", "Checking…").to_string(), Tone::Caution)
        } else if self.installing {
            (
                tr(l, "下載並驗證簽章中…", "Downloading and verifying signatures…").to_string(),
                Tone::Caution,
            )
        } else if let Some(r) = &self.installed {
            match r {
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
            }
        } else if let Some(Err(e)) = &self.result {
            (e.clone(), Tone::Err)
        } else {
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
        };
        v.push(El::Text(
            Rect::new(cx, ry, card.w - 2 * pad, s(20)),
            text,
            Font::Caption,
            tone,
        ));
        y = card.bottom() + s(m::CARD_GAP);
        y = self.sbom_card(&mut v, x, y, cw, dpi, ms);
        (v, y + s(16))
    }
}

impl AboutPage {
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
        v.push(El::Glyph(
            Rect::new(x + cw - pad - s(22), header_mid(y, hy) - s(11), s(22), s(22)),
            if self.sbom_open { CHEVRON_UP } else { CHEVRON_DOWN },
            10,
            Tone::Secondary,
        ));
        if !self.sbom_open {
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
        end_card(v, ci, ry + s(10)) + s(m::CARD_GAP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            .any(|e| matches!(e, El::Button(_, AboutHit::Install, _, _, true))));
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
            .any(|e| matches!(e, El::Button(_, AboutHit::Install, _, _, false))));
        p.click(AboutHit::Daily);
        assert!(matches!(p.cmds.last(), Some(UiCommand::ApplyConfig(_))));
    }
}
