//! Platform-neutral part of the installer: names, command line and what gets written where.

use std::path::{Path, PathBuf};

pub const PRODUCT: &str = "NasLanManager";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Must match `nlm_service::SERVICE_NAME` (= `nlm_core::PRODUCT`).
pub const SERVICE_NAME: &str = "NasLanManager";
pub const SERVICE_DISPLAY: &str = "NasLanManager";
pub const SERVICE_DESCRIPTION: &str =
    "Direct-attached NAS: DHCP / WinNAT, notification center and forwarding, NAS and UPS monitoring.";
/// Must match `nlm_manager::toast::APP_ID`; the Start-menu shortcut carries it so toasts are
/// attributed to the app.
pub const AUMID: &str = "NasLanManager.Manager";
/// Class of the tray program's hidden window (asked to close before files are replaced).
pub const TRAY_CLASS: &str = "NasLanManagerTray";
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\NasLanManager";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "NasLanManager";
pub const SHORTCUT_NAME: &str = "NasLanManager.lnk";

pub const SERVICE_EXE: &str = "nlm-service.exe";
pub const MANAGER_EXE: &str = "nlm-manager.exe";
pub const UNINSTALLER_EXE: &str = "uninstall.exe";

/// Everything the installer may put into the install folder (uninstall removes only these).
pub const KNOWN_FILES: [&str; 6] = [
    "nlm-service.exe",
    "nlm-manager.exe",
    "nlm-cli.exe",
    "LICENSE",
    "README.md",
    "uninstall.exe",
];

/// Install folder: system only writable (the service runs as LocalSystem from here, so a
/// user-writable folder would be a privilege escalation). Users may read and execute.
pub const INSTALL_DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

pub fn tr(l: Lang, zh: &'static str, en: &'static str) -> &'static str {
    match l {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Install,
    /// In-place update started by the manager's updater: same as install, keeps everything.
    Update {
        wait_pid: Option<u32>,
    },
    Uninstall {
        /// Running from the %TEMP% copy (so the install folder can be removed).
        from_temp: bool,
        /// Also delete %ProgramData%\NasLanManager (history, settings, key).
        purge_data: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub mode: Mode,
    pub quiet: bool,
    pub dir: Option<PathBuf>,
    pub lang: Option<Lang>,
}

pub const USAGE: &str = "nlm-installer [--quiet] [--dir <folder>] [--lang zh-TW|en]
nlm-installer --update [--dir <folder>] [--wait-pid <pid>]
nlm-installer --uninstall [--quiet] [--purge-data]";

/// Parses the command line (without the program name). Accepts `/s`, `/quiet`, `/u` too.
pub fn parse(args: &[String], invoked_as_uninstaller: bool) -> Result<Args, String> {
    let mut quiet = false;
    let mut dir = None;
    let mut lang = None;
    let mut update = false;
    let mut uninstall = invoked_as_uninstaller;
    let mut from_temp = false;
    let mut purge = false;
    let mut wait_pid = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let lower = a.to_ascii_lowercase();
        let mut value = |what: &str| it.next().cloned().ok_or_else(|| format!("{what} needs a value"));
        match lower.as_str() {
            "--quiet" | "--silent" | "/s" | "/quiet" => quiet = true,
            "--uninstall" | "/u" => uninstall = true,
            "--update" => update = true,
            "--from-temp" => from_temp = true,
            "--purge-data" => purge = true,
            "--dir" => dir = Some(PathBuf::from(value("--dir")?)),
            "--wait-pid" => {
                let v = value("--wait-pid")?;
                wait_pid = Some(v.parse().map_err(|_| format!("bad pid: {v}"))?);
            }
            "--lang" | "/lang" => {
                let v = value("--lang")?.to_ascii_lowercase();
                lang = Some(if v.starts_with("zh") { Lang::Zh } else { Lang::En });
            }
            _ => return Err(format!("unknown argument: {a}")),
        }
    }
    if update && uninstall {
        return Err("--update and --uninstall cannot be combined".into());
    }
    let mode = if uninstall {
        Mode::Uninstall {
            from_temp,
            purge_data: purge,
        }
    } else if update {
        Mode::Update { wait_pid }
    } else {
        Mode::Install
    };
    Ok(Args { mode, quiet, dir, lang })
}

/// Why a folder may not be used for the installation (None = fine).
///
/// The installer replaces the folder's permissions, so it must be ours: either missing,
/// empty, or already holding NasLanManager. Drive roots and Windows folders are refused.
pub fn check_dir(dir: &Path, existing_entries: Option<&[String]>) -> Option<&'static str> {
    if !dir.is_absolute() {
        return Some("the folder must be an absolute path");
    }
    if dir.parent().is_none() {
        return Some("a drive root cannot be used");
    }
    let s = dir.to_string_lossy().to_ascii_lowercase();
    if s.contains("\\windows\\") || s.ends_with("\\windows") {
        return Some("the Windows folder cannot be used");
    }
    match existing_entries {
        None => None,
        Some([]) => None,
        Some(e) if !e.iter().any(|n| n.eq_ignore_ascii_case(SERVICE_EXE)) => {
            Some("the folder is not empty and holds no NasLanManager installation")
        }
        // Only our own files (and the `<file>.<pid>.old` left by a locked one): anything else
        // stays with its own owner and permissions, and a DLL next to the service would be
        // loaded by SYSTEM.
        Some(e) if !e.iter().all(|n| is_our_file(n)) => {
            Some("the folder holds files that are not part of NasLanManager")
        }
        Some(_) => None,
    }
}

/// A file the installer itself puts into the install folder.
fn is_our_file(name: &str) -> bool {
    let known = |n: &str| KNOWN_FILES.iter().any(|k| k.eq_ignore_ascii_case(n));
    if known(name) {
        return true;
    }
    // `<known>.<pid>.old` (see `replace_file`).
    let lower = name.to_ascii_lowercase();
    lower
        .strip_suffix(".old")
        .and_then(|r| r.rsplit_once('.'))
        .is_some_and(|(base, pid)| !pid.is_empty() && pid.bytes().all(|c| c.is_ascii_digit()) && known(base))
}

/// `Size in KiB` for the "Installed apps" list.
pub fn estimated_kb(bytes: u64) -> u32 {
    bytes.div_ceil(1024).clamp(64, u32::MAX as u64) as u32
}

pub enum RegValue {
    Sz(String),
    Dword(u32),
}

/// Values of the uninstall entry (HKLM `UNINSTALL_KEY`).
pub fn uninstall_values(dir: &Path, bytes: u64, yyyymmdd: &str) -> Vec<(&'static str, RegValue)> {
    let d = dir.display();
    vec![
        ("DisplayName", RegValue::Sz(PRODUCT.into())),
        ("DisplayVersion", RegValue::Sz(VERSION.into())),
        ("Publisher", RegValue::Sz("NasLanManager Project".into())),
        ("DisplayIcon", RegValue::Sz(format!("{d}\\{MANAGER_EXE},0"))),
        ("InstallDate", RegValue::Sz(yyyymmdd.into())),
        ("InstallLocation", RegValue::Sz(dir.to_string_lossy().into_owned())),
        (
            "UninstallString",
            RegValue::Sz(format!("\"{d}\\{UNINSTALLER_EXE}\" --uninstall")),
        ),
        (
            "QuietUninstallString",
            RegValue::Sz(format!("\"{d}\\{UNINSTALLER_EXE}\" --uninstall --quiet")),
        ),
        ("EstimatedSize", RegValue::Dword(estimated_kb(bytes))),
        ("NoModify", RegValue::Dword(1)),
        ("NoRepair", RegValue::Dword(1)),
    ]
}

pub fn quoted(p: &Path) -> String {
    format!("\"{}\"", p.display())
}

/// Local calendar date `YYYYMMDD` for Unix seconds shifted by `offset` seconds.
pub fn yyyymmdd(unix: i64, offset: i64) -> String {
    let days = (unix + offset).div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The install folder is owned by Administrators, not by whoever created it: an owner
    /// may always rewrite the ACL, so a user-made folder given with --dir would stay theirs.
    #[test]
    fn install_folder_owner_is_administrators() {
        assert!(INSTALL_DIR_SDDL.starts_with("O:BA"), "{INSTALL_DIR_SDDL}");
        assert!(INSTALL_DIR_SDDL.contains("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"));
    }

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn command_lines() {
        assert_eq!(parse(&[], false).unwrap().mode, Mode::Install);
        let a = parse(&v(&["/S", "--dir", r"D:\Apps\NLM", "--lang", "zh-TW"]), false).unwrap();
        assert!(a.quiet);
        assert_eq!(a.dir, Some(PathBuf::from(r"D:\Apps\NLM")));
        assert_eq!(a.lang, Some(Lang::Zh));
        assert_eq!(
            parse(&v(&["--update", "--wait-pid", "42"]), false).unwrap().mode,
            Mode::Update { wait_pid: Some(42) }
        );
        assert_eq!(
            parse(&v(&["--purge-data"]), true).unwrap().mode,
            Mode::Uninstall {
                from_temp: false,
                purge_data: true
            }
        );
        assert!(parse(&v(&["--dir"]), false).is_err());
        assert!(parse(&v(&["--wait-pid", "x"]), false).is_err());
        assert!(parse(&v(&["--bogus"]), false).is_err());
        assert!(parse(&v(&["--update", "--uninstall"]), false).is_err());
    }

    #[test]
    fn folders() {
        // Paths are Windows-style; on Linux only the relative / entries checks are meaningful,
        // so build them with `/` there.
        let base = if cfg!(windows) {
            r"C:\Program Files\NasLanManager"
        } else {
            "/opt/x/NasLanManager"
        };
        let dir = Path::new(base);
        assert_eq!(check_dir(dir, None), None);
        assert_eq!(check_dir(dir, Some(&[])), None);
        assert_eq!(
            check_dir(
                dir,
                Some(&v(&["NLM-SERVICE.EXE", "nlm-manager.exe.4242.old", "LICENSE"]))
            ),
            None
        );
        // A folder prepared by someone else: a dummy service plus a DLL the SYSTEM service
        // would load from its own folder.
        assert!(check_dir(dir, Some(&v(&["nlm-service.exe", "version.dll"]))).is_some());
        assert!(check_dir(dir, Some(&v(&["nlm-service.exe", "x.old"]))).is_some());
        assert!(check_dir(dir, Some(&v(&["nlm-service.exe", "evil.dll.1.old"]))).is_some());
        assert!(check_dir(dir, Some(&v(&["photos"]))).is_some());
        assert!(check_dir(Path::new("relative"), None).is_some());
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        assert!(check_dir(Path::new(root), None).is_some());
    }

    #[test]
    fn registry_values() {
        let vals = uninstall_values(Path::new(r"C:\Program Files\NasLanManager"), 5 << 20, "20261121");
        let get = |k: &str| match &vals.iter().find(|(n, _)| *n == k).unwrap().1 {
            RegValue::Sz(s) => s.clone(),
            RegValue::Dword(d) => d.to_string(),
        };
        assert_eq!(
            get("UninstallString"),
            r#""C:\Program Files\NasLanManager\uninstall.exe" --uninstall"#
        );
        assert_eq!(get("EstimatedSize"), "5120");
        assert_eq!(get("DisplayVersion"), VERSION);
        assert_eq!(estimated_kb(1), 64);
    }

    #[test]
    fn dates() {
        assert_eq!(yyyymmdd(0, 0), "19700101");
        // 2026-11-21 08:00 UTC is 16:00 in Taipei.
        assert_eq!(yyyymmdd(1_795_248_000, 8 * 3600), "20261121");
        // 15:00 UTC the day before is 23:00 on the 20th in Taipei.
        assert_eq!(yyyymmdd(1_795_248_000 - 17 * 3600, 8 * 3600), "20261120");
        assert_eq!(yyyymmdd(951_782_400, 0), "20000229");
    }
}
