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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    /// Symbolic link or junction.
    Link,
}

/// What is at the install folder's path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    /// The folder itself is a symbolic link or junction.
    pub link: bool,
    pub entries: Vec<(String, Kind)>,
}

/// Reads the folder (None = there is none). Anything that cannot be read is an error, never
/// "missing" or "empty".
pub fn read_existing(dir: &Path) -> std::io::Result<Option<Existing>> {
    let kind = |t: std::fs::FileType| match t {
        t if t.is_symlink() => Kind::Link,
        t if t.is_dir() => Kind::Folder,
        _ => Kind::File,
    };
    let link = match std::fs::symlink_metadata(dir) {
        Ok(m) => kind(m.file_type()) == Kind::Link,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut entries = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        entries.push((e.file_name().to_string_lossy().into_owned(), kind(e.file_type()?)));
    }
    Ok(Some(Existing { link, entries }))
}

/// Why a folder may not be used for the installation (None = fine).
///
/// The installer replaces the folder's permissions, so it must be ours: either missing,
/// empty, or already holding NasLanManager. Drive roots and Windows folders are refused.
pub fn check_dir(dir: &Path, existing: Option<&Existing>) -> Option<&'static str> {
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
    let existing = existing?;
    if existing.link {
        return Some("the folder is a link to another folder");
    }
    match existing.entries.as_slice() {
        [] => None,
        e if !e.iter().any(|(n, _)| n.eq_ignore_ascii_case(SERVICE_EXE)) => {
            Some("the folder is not empty and holds no NasLanManager installation")
        }
        // Only our own files (and the `<file>.<pid>.old` left by a locked one): anything else
        // stays with its own owner and permissions, and a DLL next to the service would be
        // loaded by SYSTEM. A subfolder or link is never ours, whatever its name.
        e if !e.iter().all(|(n, k)| *k == Kind::File && is_our_file(n)) => {
            Some("the folder holds files that are not part of NasLanManager")
        }
        _ => None,
    }
}

/// `check_dir` again, once the folder exists with its final permissions and before anything
/// is written: until then other accounts could still put files into a folder they can write.
pub fn recheck_dir(dir: &Path, existing: Option<&Existing>) -> Option<&'static str> {
    match existing {
        None => Some("the folder no longer exists"),
        found => check_dir(dir, found),
    }
}

/// One entry of a folder's access list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ace {
    /// ACE type: 0 allow, 1 deny.
    pub kind: u8,
    pub flags: u8,
    pub mask: u32,
    pub sid: String,
}

/// Who owns a folder and who may do what with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub owner: String,
    /// None: no access list, everyone may do everything.
    pub aces: Option<Vec<Ace>>,
}

/// SYSTEM, Administrators, TrustedInstaller.
const TRUSTED: [&str; 3] = [
    "S-1-5-18",
    "S-1-5-32-544",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// Adding, deleting or renaming something in a folder, changing its attributes (enough to turn
/// it into a link), permissions or owner; and the generic rights that contain these.
const CHANGE_RIGHTS: u32 = 0x0002 | 0x0004 | 0x0010 | 0x0040 | 0x0100 | 0x000D_0000 | 0x5000_0000;

/// Why a folder that already holds something cannot be trusted (None = only administrators
/// could change it).
///
/// `registered`: HKLM, which only administrators can write, names this folder as the current
/// installation. v0.1.0 to v0.1.4 set the access list but not the owner, so with `--dir` the
/// owner can still be the account that made the folder. Refusing that would block the update
/// that corrects the owner.
pub fn check_access(a: &Access, registered: bool) -> Option<&'static str> {
    const INHERIT_ONLY: u8 = 0x08;
    // For an update another folder is no answer.
    const REGISTERED: &str = "other accounts than administrators can change the folder; remove their write \
        permission, or uninstall NasLanManager and install it again (its data is kept by default)";
    if !registered && !TRUSTED.contains(&a.owner.as_str()) {
        return Some("the owner of the folder is not SYSTEM or Administrators; choose a new or empty folder");
    }
    let Some(aces) = &a.aces else {
        if registered {
            return Some(REGISTERED);
        }
        return Some("the folder has no access list, everyone can change it; choose a new or empty folder");
    };
    for ace in aces.iter().filter(|e| e.flags & INHERIT_ONLY == 0) {
        match ace.kind {
            // A deny entry is not counted in favour of the folder.
            1 => {}
            0 if ace.mask & CHANGE_RIGHTS == 0 || TRUSTED.contains(&ace.sid.as_str()) => {}
            0 if registered => return Some(REGISTERED),
            0 => return Some("other accounts than administrators can change the folder; choose a new or empty folder"),
            _ => return Some("the permissions of the folder cannot be judged; choose a new or empty folder"),
        }
    }
    None
}

/// `\\?\C:\x` as `C:\x`; None for anything that is not on a drive letter (network folders).
pub fn local_path(full: &str) -> Option<PathBuf> {
    let p = full.strip_prefix(r"\\?\")?;
    let b = p.as_bytes();
    (b.len() > 3 && b[0].is_ascii_alphabetic() && &b[1..3] == b":\\").then(|| PathBuf::from(p))
}

/// The same folder by name (Windows ignores case; a trailing separator does not count).
pub fn same_folder(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    norm(a) == norm(b)
}

/// The result of the steps after the service was stopped. If they failed and the service was
/// running before, `start` is tried; the second value is the outcome of that.
pub fn or_start_again(
    result: Result<(), String>,
    was_running: bool,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), (String, Option<Result<(), String>>)> {
    result.map_err(|e| (e, was_running.then(start)))
}

/// The error of a failed update with what happened to the service (from `or_start_again`).
/// Its executable is the first file replaced, so what runs now may be the new version.
pub fn update_failed(error: &str, started: Option<Result<(), String>>, l: Lang) -> String {
    match started {
        None => error.to_string(),
        Some(Ok(())) => format!(
            "{error}\n{}",
            tr(
                l,
                "服務已啟動；程式檔案可能只更新了一部分，請重新執行安裝程式。",
                "The service is running; the program files may be only partly updated. Run the installer again.",
            )
        ),
        Some(Err(e)) => format!(
            "{error}\n{}{e}",
            tr(l, "無法啟動服務：", "The service could not be started: ")
        ),
    }
}

/// The service after waiting for it to stop has failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterStop {
    Stopped,
    /// Still stopping, or its state could not be read.
    Stopping,
    Running,
}

/// The error of an update given up because the service did not stop in time; no file was
/// replaced. If the service has stopped by now, `start` is tried.
pub fn stop_failed(error: &str, now: AfterStop, start: impl FnOnce() -> Result<(), String>, l: Lang) -> String {
    match now {
        AfterStop::Running => error.to_string(),
        AfterStop::Stopping => format!(
            "{error}\n{}",
            tr(
                l,
                "服務可能稍後停止，且不會自動啟動。請在它停止後手動啟動服務，或重新執行安裝程式。程式檔案未變更。",
                "The service may still stop later and is not started again automatically. Start it by hand once it has stopped, or run the installer again. The program files were not changed.",
            )
        ),
        AfterStop::Stopped => match start() {
            Ok(()) => format!(
                "{error}\n{}",
                tr(
                    l,
                    "服務已重新啟動，程式檔案未變更。",
                    "The service was started again; the program files were not changed.",
                )
            ),
            Err(e) => update_failed(error, Some(Err(e)), l),
        },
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
        let check_dir = |dir: &Path, names: Option<&[&str]>| super::check_dir(dir, names.map(files).as_ref());
        assert_eq!(check_dir(dir, None), None);
        assert_eq!(check_dir(dir, Some(&[])), None);
        assert_eq!(
            check_dir(dir, Some(&["NLM-SERVICE.EXE", "nlm-manager.exe.4242.old", "LICENSE"])),
            None
        );
        // A folder prepared by someone else: a dummy service plus a DLL the SYSTEM service
        // would load from its own folder.
        assert!(check_dir(dir, Some(&["nlm-service.exe", "version.dll"])).is_some());
        assert!(check_dir(dir, Some(&["nlm-service.exe", "x.old"])).is_some());
        assert!(check_dir(dir, Some(&["nlm-service.exe", "evil.dll.1.old"])).is_some());
        assert!(check_dir(dir, Some(&["photos"])).is_some());
        assert!(check_dir(Path::new("relative"), None).is_some());
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        assert!(check_dir(Path::new(root), None).is_some());
    }

    fn files(names: &[&str]) -> Existing {
        Existing {
            link: false,
            entries: names.iter().map(|n| (n.to_string(), Kind::File)).collect(),
        }
    }

    /// The check after the folder's permissions were set: what may be there is the same as
    /// before the confirmation, and a folder that is gone is refused, not treated as new.
    #[test]
    fn folder_checked_again() {
        let dir = std::env::temp_dir().join("NasLanManager");
        assert_eq!(recheck_dir(&dir, Some(&files(&[]))), None);
        let update = files(&["nlm-service.exe", "nlm-cli.exe.7.old", "uninstall.exe"]);
        assert_eq!(recheck_dir(&dir, Some(&update)), None);
        assert!(recheck_dir(&dir, None).is_some());
        assert!(recheck_dir(&dir, Some(&files(&["version.dll"]))).is_some());
        assert!(recheck_dir(&dir, Some(&files(&["nlm-service.exe", "version.dll"]))).is_some());
    }

    /// Our own names count only as plain files; a link would lead the write elsewhere.
    #[test]
    fn links_and_subfolders_are_refused() {
        let dir = std::env::temp_dir().join("NasLanManager");
        for kind in [Kind::Folder, Kind::Link] {
            for name in ["nlm-service.exe", "LICENSE", "nlm-cli.exe.7.old"] {
                let mut e = files(&["nlm-service.exe"]);
                e.entries.push((name.into(), kind));
                assert!(check_dir(&dir, Some(&e)).is_some(), "{name} {kind:?}");
            }
        }
        let mut e = files(&[]);
        e.link = true;
        assert!(check_dir(&dir, Some(&e)).is_some());
    }

    const USERS: &str = "S-1-5-32-545";
    const PERSON: &str = "S-1-5-21-1-2-3-1001";

    fn allow(sid: &str, mask: u32) -> Ace {
        Ace {
            kind: 0,
            flags: 3,
            mask,
            sid: sid.into(),
        }
    }

    /// What INSTALL_DIR_SDDL gives.
    fn installed(owner: &str) -> Access {
        Access {
            owner: owner.into(),
            aces: Some(vec![
                allow("S-1-5-18", 0x1f01ff),
                allow("S-1-5-32-544", 0x1f01ff),
                allow(USERS, 0x1200a9),
            ]),
        }
    }

    #[test]
    fn existing_installations_are_accepted() {
        // v0.1.5 and later; earlier ones when the installer created the folder (the default
        // owner of an elevated administrator is the group).
        for registered in [false, true] {
            assert_eq!(check_access(&installed("S-1-5-32-544"), registered), None);
            assert_eq!(check_access(&installed("S-1-5-18"), registered), None);
        }
        // v0.1.0 to v0.1.4 with --dir on a folder somebody had made before.
        assert_eq!(check_access(&installed(PERSON), true), None);
        assert!(check_access(&installed(PERSON), false).is_some());
    }

    #[test]
    fn changeable_folders_are_refused() {
        let with = |ace: Ace| {
            let mut a = installed("S-1-5-32-544");
            a.aces.as_mut().unwrap().push(ace);
            // The registry entry excuses the owner only.
            assert_eq!(check_access(&a, false).is_some(), check_access(&a, true).is_some());
            check_access(&a, true)
        };
        for right in [
            0x2,
            0x4,
            0x10,
            0x40,
            0x100,
            0x1_0000,
            0x4_0000,
            0x8_0000,
            0x4000_0000,
            0x1000_0000,
            0x1301bf,
        ] {
            assert!(with(allow(USERS, right)).is_some(), "{right:#x}");
            assert!(with(allow("S-1-1-0", right)).is_some(), "{right:#x}");
        }
        // Reading, and entries that only apply to what is created later.
        assert_eq!(with(allow(USERS, 0xA000_0000 | 0x1200a9)), None);
        let mut later = allow("S-1-3-0", 0x1000_0000);
        later.flags = 0x0b;
        assert_eq!(with(later), None);
        // Deny entries do not help, unknown kinds are not guessed.
        let mut deny = allow(USERS, 0x1f01ff);
        deny.kind = 1;
        assert_eq!(with(deny.clone()), None);
        deny.kind = 9;
        assert!(with(deny).is_some());
        let mut open = installed("S-1-5-18");
        open.aces = None;
        assert!(check_access(&open, true).is_some());
    }

    #[test]
    fn paths_of_open_folders() {
        assert_eq!(local_path(r"\\?\D:\Apps\NLM"), Some(PathBuf::from(r"D:\Apps\NLM")));
        for p in [r"\\?\UNC\nas\x", r"\\?\Volume{1}\x", r"\\?\D:\", r"D:\Apps", ""] {
            assert_eq!(local_path(p), None, "{p}");
        }
        assert!(same_folder(Path::new(r"D:\Apps\NLM\"), Path::new("d:/apps/nlm")));
        assert!(!same_folder(Path::new(r"D:\Apps\NLM"), Path::new(r"D:\Apps\NLM2")));
    }

    #[test]
    fn service_is_started_again_after_a_failure() {
        let none = || -> Result<(), String> { panic!("not to be started") };
        assert_eq!(or_start_again(Ok(()), true, none), Ok(()));
        assert_eq!(or_start_again(Err("e".into()), false, none), Err(("e".into(), None)));
        assert_eq!(
            or_start_again(Err("e".into()), true, || Err("s".into())),
            Err(("e".into(), Some(Err("s".into()))))
        );
        assert_eq!(
            or_start_again(Err("e".into()), true, || Ok(())),
            Err(("e".into(), Some(Ok(()))))
        );
    }

    #[test]
    fn failed_update_says_what_to_do_about_the_service() {
        for l in [Lang::Zh, Lang::En] {
            assert_eq!(update_failed("e", None, l), "e");
            let started = update_failed("e", Some(Ok(())), l);
            assert!(
                started.starts_with("e\n") && started.contains(tr(l, "重新執行安裝程式", "Run the installer again"))
            );
            assert!(update_failed("e", Some(Err("s".into())), l).ends_with('s'));
        }
    }

    #[test]
    fn service_that_did_not_stop_in_time() {
        let none = || -> Result<(), String> { panic!("not to be started") };
        for l in [Lang::Zh, Lang::En] {
            // Still running: nothing changed, nothing to do.
            assert_eq!(stop_failed("e", AfterStop::Running, none, l), "e");
            let stopping = stop_failed("e", AfterStop::Stopping, none, l);
            assert!(stopping.contains(tr(l, "可能稍後停止", "may still stop later")));
            // Stopped in the meantime: started, and no files were touched.
            let started = stop_failed("e", AfterStop::Stopped, || Ok(()), l);
            assert!(started.contains(tr(l, "程式檔案未變更", "files were not changed")));
            assert!(stop_failed("e", AfterStop::Stopped, || Err("s".into()), l).ends_with('s'));
        }
    }

    /// "Choose another folder" does not help someone updating an installation.
    #[test]
    fn registered_installation_gets_its_own_advice() {
        let mut a = installed("S-1-5-32-544");
        a.aces.as_mut().unwrap().push(allow(USERS, 0x1301bf));
        assert!(check_access(&a, false)
            .unwrap()
            .contains("choose a new or empty folder"));
        assert!(check_access(&a, true).unwrap().contains("uninstall"));
        a.aces = None;
        assert!(check_access(&a, true).unwrap().contains("uninstall"));
    }

    #[test]
    fn reads_a_real_folder() {
        let base = std::env::temp_dir().join(format!("nlm-plan-{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let dir = base.join("app");
        assert_eq!(read_existing(&dir).unwrap(), None);
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(read_existing(&dir).unwrap(), Some(files(&[])));
        std::fs::write(dir.join("LICENSE"), b"x").unwrap();
        // A file is not a folder: an error, not "missing".
        assert!(read_existing(&dir.join("LICENSE")).is_err());
        assert_eq!(read_existing(&dir).unwrap(), Some(files(&["LICENSE"])));
        std::fs::create_dir(dir.join("sub")).unwrap();
        let kinds = |d: &Path| read_existing(d).unwrap().unwrap().entries;
        assert!(kinds(&dir).contains(&("sub".into(), Kind::Folder)));
        // A junction needs no privilege, so any user can place one.
        #[cfg(windows)]
        {
            let link = base.join("link");
            for l in [&link, &dir.join("inner")] {
                let made = std::process::Command::new("cmd")
                    .args(["/c", "mklink", "/J"])
                    .arg(l)
                    .arg(&base)
                    .output()
                    .unwrap();
                assert!(made.status.success());
            }
            assert!(read_existing(&link).unwrap().unwrap().link);
            assert!(kinds(&dir).contains(&("inner".into(), Kind::Link)));
            std::fs::remove_dir(link).unwrap();
            std::fs::remove_dir(dir.join("inner")).unwrap();
        }
        std::fs::remove_dir(dir.join("sub")).unwrap();
        std::fs::remove_file(dir.join("LICENSE")).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        std::fs::remove_dir(&base).unwrap();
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
