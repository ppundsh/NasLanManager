//! Per-user preferences of the control center: the language and whether it starts at sign-in.
//! Kept in `%LOCALAPPDATA%\NasLanManager[-dev]\manager.json`, not in the service's
//! configuration, so changing them needs no administrator.
//!
//! Start at sign-in: the installer's HKLM Run entry starts `nlm-manager.exe --autostart` for
//! every user; a user who turned it off gets a process that exits at once.

#![cfg_attr(not(windows), allow(dead_code))]

use crate::text::Lang;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
    /// None: follow the Windows display language.
    pub language: Option<Lang>,
    pub autostart: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            language: None,
            autostart: true,
        }
    }
}

/// The languages offered, in menu order (None = Windows).
pub const CHOICES: [Option<Lang>; 4] = [None, Some(Lang::Zh), Some(Lang::En), Some(Lang::Ja)];

/// A language's own name (shown the same in every language, as Windows does).
pub fn choice_label(c: Option<Lang>, l: Lang) -> String {
    match c {
        None => match l {
            Lang::Zh => "跟隨 Windows".into(),
            Lang::En => "Same as Windows".into(),
            Lang::Ja => "Windows に合わせる".into(),
        },
        Some(Lang::Zh) => "繁體中文".into(),
        Some(Lang::En) => "English".into(),
        Some(Lang::Ja) => "日本語".into(),
    }
}

fn code(l: Lang) -> &'static str {
    match l {
        Lang::Zh => "zh-TW",
        Lang::En => "en",
        Lang::Ja => "ja",
    }
}

impl Prefs {
    pub fn parse(text: &str) -> Self {
        let mut p = Prefs::default();
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
            return p;
        };
        p.language = match v.get("language").and_then(|x| x.as_str()) {
            Some("zh-TW") => Some(Lang::Zh),
            Some("en") => Some(Lang::En),
            Some("ja") => Some(Lang::Ja),
            _ => None,
        };
        if let Some(a) = v.get("autostart").and_then(|x| x.as_bool()) {
            p.autostart = a;
        }
        p
    }

    pub fn to_json(self) -> String {
        let v = serde_json::json!({
            "language": self.language.map(code).unwrap_or("auto"),
            "autostart": self.autostart,
        });
        serde_json::to_string_pretty(&v).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|t| Self::parse(&t))
            .unwrap_or_default()
    }

    pub fn save_to(self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(path, self.to_json())
    }
}

static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static CURRENT: RwLock<Option<Prefs>> = RwLock::new(None);

/// Where the preferences live; call once at start-up.
pub fn init(dev: bool) {
    let _ = PATH.set(std::env::var_os("LOCALAPPDATA").map(|d| {
        PathBuf::from(d)
            .join(if dev { "NasLanManager-dev" } else { "NasLanManager" })
            .join("manager.json")
    }));
}

pub fn get() -> Prefs {
    if let Some(p) = *CURRENT.read().unwrap_or_else(|e| e.into_inner()) {
        return p;
    }
    let p = PATH
        .get()
        .and_then(|p| p.as_deref())
        .map(Prefs::load_from)
        .unwrap_or_default();
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(p);
    p
}

pub fn set(p: Prefs) -> Result<(), String> {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(p);
    match PATH.get().and_then(|p| p.as_deref()) {
        Some(path) => p.save_to(path).map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

/// The language in use: the user's choice, else Windows' (`system`).
pub fn lang(system: Lang) -> Lang {
    get().language.unwrap_or(system)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        assert_eq!(Prefs::parse("garbage"), Prefs::default());
        assert!(Prefs::default().autostart);
        let p = Prefs {
            language: Some(Lang::Ja),
            autostart: false,
        };
        assert_eq!(Prefs::parse(&p.to_json()), p);
        let auto = Prefs {
            language: None,
            autostart: true,
        };
        assert_eq!(Prefs::parse(&auto.to_json()), auto);
        let dir = std::env::temp_dir().join(format!("nlm-prefs-{}", std::process::id()));
        let path = dir.join("manager.json");
        p.save_to(&path).unwrap();
        assert_eq!(Prefs::load_from(&path), p);
        let _ = std::fs::remove_dir_all(dir);
    }
}
