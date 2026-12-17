//! Win32 side of the installer. Runs elevated (manifest `requireAdministrator`).
//!
//! Install / update:
//!  1. stop the service, ask tray programs in this session to exit
//!  2. create the folder and give it a system-only DACL (the service runs from it)
//!  3. unpack the program files (locked files are renamed to `*.old` first)
//!  4. copy this program as `uninstall.exe`
//!  5. create or update the service (auto start, LocalSystem, restart on failure), start it
//!  6. Start-menu shortcut (all users) with the toast AppUserModelID, HKLM Run entry for the
//!     tray program, "Installed apps" entry
//!
//! Uninstall reverses it; the data folder (%ProgramData%\NasLanManager: history, settings,
//! database key) is kept unless the user agrees or `--purge-data` is given.
//! TODO(M2): once the service creates network objects (firewall rules, NetNat), uninstall must
//! ask it to remove them first (`nlm-service --cleanup-network`), never by name guessing here.

use crate::payload;
use crate::plan::{self, tr, Args, Lang, Mode, RegValue};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::{Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SERVICE_DOES_NOT_EXIST, HLOCAL, LPARAM, WPARAM};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    REG_DWORD, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, StartServiceW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE,
    SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL,
    SERVICE_FAILURE_ACTIONSW, SERVICE_STATUS, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowExW, FindWindowW, MessageBoxW, PostMessageW, ASFW_ANY, IDYES, MB_DEFBUTTON2,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    MESSAGEBOX_STYLE, WM_CLOSE,
};

static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.bin"));

/// Steps done, shown at the end (and printed in quiet mode).
struct Log {
    lines: Vec<String>,
    quiet: bool,
}

impl Log {
    fn step(&mut self, s: impl Into<String>) {
        let s = s.into();
        if self.quiet {
            eprintln!("{s}");
        }
        self.lines.push(s);
    }
}

fn detect_lang() -> Lang {
    // SAFETY: plain query.
    if unsafe { GetUserDefaultUILanguage() } & 0x3ff == 0x04 {
        Lang::Zh
    } else {
        Lang::En
    }
}

fn message(text: &str, title: &str, style: MESSAGEBOX_STYLE) -> bool {
    // No owner window, so bring the box to the front: the uninstaller continues in a %TEMP%
    // copy that would otherwise open its questions behind the Settings window.
    let style = style | MB_SETFOREGROUND | MB_TOPMOST;
    // SAFETY: valid strings; no owner window.
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), style) == IDYES }
}

pub fn main() -> i32 {
    // SAFETY: process-wide settings at startup. Only System32 is searched for DLLs, so a DLL
    // planted next to the downloaded installer cannot be loaded.
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let as_uninstaller = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|n| n.contains("uninstall"));
    let args = match plan::parse(&argv, as_uninstaller) {
        Ok(a) => a,
        Err(e) => {
            let text = format!("{e}\n\n{}", plan::USAGE);
            eprintln!("{text}");
            message(&text, "NasLanManager", MB_OK | MB_ICONERROR);
            return 2;
        }
    };
    let lang = args.lang.unwrap_or_else(detect_lang);
    match args.mode.clone() {
        Mode::Install => install(&args, lang, None),
        Mode::Update { wait_pid } => install(&args, lang, Some(wait_pid)),
        Mode::Uninstall { from_temp, purge_data } => uninstall(&args, lang, from_temp, purge_data),
    }
}

// ---------------------------------------------------------------------------------------------
// Paths and registry

/// A system folder from the known-folder API. The installer runs elevated but with the
/// user's environment, which the user can change, so `%ProgramData%` and the like are not
/// read from it (docs/security-review.zh-TW.md L6).
fn env_path(var: &str) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramData, FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
    };
    let id = match var {
        "ProgramData" => &FOLDERID_ProgramData,
        "ProgramW6432" | "ProgramFiles" => &FOLDERID_ProgramFiles,
        _ => return None,
    };
    // SAFETY: the returned string is copied, then freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

fn read_sz(root: HKEY, key: &str, value: &str) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: buffer and length describe the same allocation.
    let r = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(key),
            &HSTRING::from(value),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return None;
    }
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').to_string())
}

fn write_value(root: HKEY, key: &str, name: &str, value: &RegValue) -> Result<(), String> {
    let (kind, bytes): (u32, Vec<u8>) = match value {
        RegValue::Sz(s) => (
            REG_SZ.0,
            s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect(),
        ),
        RegValue::Dword(d) => (REG_DWORD.0, d.to_le_bytes().to_vec()),
    };
    // SAFETY: pointer and length describe `bytes`.
    let r = unsafe {
        RegSetKeyValueW(
            root,
            &HSTRING::from(key),
            &HSTRING::from(name),
            kind,
            Some(bytes.as_ptr().cast()),
            bytes.len() as u32,
        )
    };
    r.ok().map_err(|e| format!("registry {key}\\{name}: {e}"))
}

fn default_dir() -> PathBuf {
    if let Some(d) = read_sz(HKEY_LOCAL_MACHINE, plan::UNINSTALL_KEY, "InstallLocation").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    env_path("ProgramW6432")
        .or_else(|| env_path("ProgramFiles"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join(plan::PRODUCT)
}

fn shortcut_path() -> Option<PathBuf> {
    env_path("ProgramData").map(|d| {
        d.join(r"Microsoft\Windows\Start Menu\Programs")
            .join(plan::SHORTCUT_NAME)
    })
}

fn data_dir() -> Option<PathBuf> {
    env_path("ProgramData").map(|d| d.join(plan::PRODUCT))
}

fn utc_offset() -> i64 {
    let mut tz = TIME_ZONE_INFORMATION::default();
    // SAFETY: valid out pointer.
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    let bias = tz.Bias + if id == 2 { tz.DaylightBias } else { tz.StandardBias };
    -(bias as i64) * 60
}

fn today() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    plan::yyyymmdd(now, utc_offset())
}

// ---------------------------------------------------------------------------------------------
// Folder permissions

/// Creates `dir` with the install folder's ACL already on it (in the creating call, so there
/// is no moment where another account could put something in, M1). Fails if it exists.
fn create_protected_dir(dir: &Path) -> Result<(), String> {
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    // SAFETY: the descriptor is allocated by Windows, used only during the call, then freed.
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(plan::INSTALL_DIR_SDDL),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| format!("SDDL: {e}"))?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let r =
            CreateDirectoryW(&HSTRING::from(dir.as_os_str()), Some(&sa)).map_err(|e| format!("{}: {e}", dir.display()));
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

fn protect_dir(dir: &Path) -> Result<(), String> {
    // SAFETY: the descriptor is allocated by Windows and freed with LocalFree; the DACL pointer
    // points into it and is only used before that.
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(plan::INSTALL_DIR_SDDL),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| format!("SDDL: {e}"))?;
        let mut present = false.into();
        let mut defaulted = false.into();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut owner = PSID::default();
        let mut owner_defaulted = false.into();
        let r = GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted)
            .and_then(|_| GetSecurityDescriptorOwner(sd, &mut owner, &mut owner_defaulted))
            .map_err(|e| format!("DACL: {e}"))
            .and_then(|_| {
                // The owner too: a folder a user created (--dir) would otherwise stay theirs,
                // and an owner can always rewrite the ACL.
                SetNamedSecurityInfoW(
                    &HSTRING::from(dir.as_os_str()),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    Some(owner),
                    None,
                    Some(dacl),
                    None,
                )
                .ok()
                .map_err(|e| format!("{}: {e}", dir.display()))
            });
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

// ---------------------------------------------------------------------------------------------
// Service

struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: handle owned by this guard.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn scm() -> Result<Handle, String> {
    // SAFETY: plain call.
    unsafe { OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) }
        .map(Handle)
        .map_err(|e| format!("Service Control Manager: {e}"))
}

/// The service if it exists.
fn open_service(scm: &Handle) -> Result<Option<Handle>, String> {
    // SAFETY: valid SCM handle and name.
    match unsafe { OpenServiceW(scm.0, &HSTRING::from(plan::SERVICE_NAME), SERVICE_ALL_ACCESS) } {
        Ok(h) => Ok(Some(Handle(h))),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(e) => Err(format!("open service: {e}")),
    }
}

fn stop_service(svc: &Handle) -> Result<(), String> {
    let mut st = SERVICE_STATUS::default();
    // SAFETY: valid handle and out pointer.
    unsafe {
        QueryServiceStatus(svc.0, &mut st).map_err(|e| format!("query service: {e}"))?;
        if st.dwCurrentState == SERVICE_STOPPED {
            return Ok(());
        }
        let _ = ControlService(svc.0, SERVICE_CONTROL_STOP, &mut st);
        // The service finishes a running network change before it stops (up to 60 s).
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
            if QueryServiceStatus(svc.0, &mut st).is_ok() && st.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
        }
    }
    Err("the service did not stop within 90 s".into())
}

fn configure_service(svc: &Handle) -> Result<(), String> {
    let mut desc: Vec<u16> = plan::SERVICE_DESCRIPTION.encode_utf16().chain([0]).collect();
    let info = SERVICE_DESCRIPTIONW {
        lpDescription: PWSTR(desc.as_mut_ptr()),
    };
    let mut actions = [
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 5_000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 5_000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 60_000,
        },
    ];
    let failure = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 86_400,
        lpRebootMsg: PWSTR::null(),
        lpCommand: PWSTR::null(),
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
    };
    // SAFETY: the structures and their buffers outlive the calls.
    unsafe {
        ChangeServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some(&info as *const _ as *const c_void),
        )
        .map_err(|e| format!("service description: {e}"))?;
        ChangeServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some(&failure as *const _ as *const c_void),
        )
        .map_err(|e| format!("service recovery: {e}"))?;
    }
    Ok(())
}

/// Creates the service or points the existing one at `exe`, then starts it.
fn install_service(exe: &Path, log: &mut Log, l: Lang) -> Result<(), String> {
    let scm = scm()?;
    // Quoted: the path contains spaces (an unquoted service path is a known escalation).
    let bin = HSTRING::from(plan::quoted(exe));
    let svc = match open_service(&scm)? {
        Some(svc) => {
            // SAFETY: valid handle; None keeps the current value.
            unsafe {
                ChangeServiceConfigW(
                    svc.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    &bin,
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    &HSTRING::from(plan::SERVICE_DISPLAY),
                )
            }
            .map_err(|e| format!("update service: {e}"))?;
            log.step(tr(l, "已更新服務設定", "Service configuration updated"));
            svc
        }
        None => {
            // SAFETY: valid handle and strings; account None = LocalSystem.
            let h = unsafe {
                CreateServiceW(
                    scm.0,
                    &HSTRING::from(plan::SERVICE_NAME),
                    &HSTRING::from(plan::SERVICE_DISPLAY),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    &bin,
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
            }
            .map_err(|e| format!("create service: {e}"))?;
            log.step(tr(l, "已建立服務", "Service created"));
            Handle(h)
        }
    };
    configure_service(&svc)?;
    // SAFETY: valid handle, no arguments.
    unsafe { StartServiceW(svc.0, None) }.map_err(|e| format!("start service: {e}"))?;
    log.step(tr(l, "已啟動服務", "Service started"));
    Ok(())
}

fn remove_service(log: &mut Log, l: Lang) -> Result<(), String> {
    let scm = scm()?;
    let Some(svc) = open_service(&scm)? else { return Ok(()) };
    stop_service(&svc)?;
    // SAFETY: valid handle.
    unsafe { DeleteService(svc.0) }.map_err(|e| format!("delete service: {e}"))?;
    log.step(tr(l, "已移除服務", "Service removed"));
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Processes, files, shortcut

/// Asks every tray program on this desktop to exit and waits up to 5 s. Instances in other
/// sessions keep running; their locked files are renamed instead.
fn close_tray_programs() -> usize {
    let class = HSTRING::from(plan::TRAY_CLASS);
    let mut n = 0;
    // SAFETY: plain window lookups and posted messages.
    unsafe {
        let mut prev = None;
        while let Ok(h) = FindWindowExW(None, prev, &class, PCWSTR::null()) {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            prev = Some(h);
            n += 1;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while n > 0 && Instant::now() < deadline && FindWindowW(&class, PCWSTR::null()).is_ok() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    n
}

fn wait_for_process(pid: u32, timeout: Duration) {
    // SAFETY: the handle is closed before returning.
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, timeout.as_millis() as u32);
            let _ = CloseHandle(h);
        }
    }
}

fn delete_on_reboot(p: &Path) {
    // SAFETY: plain call (allowed for administrators).
    unsafe {
        let _ = MoveFileExW(
            &HSTRING::from(p.as_os_str()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        );
    }
}

fn remove_old_files(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("old")) && std::fs::remove_file(&p).is_err() {
                delete_on_reboot(&p);
            }
        }
    }
}

/// Writes `data` to `dest`; a file in use (a running exe) is renamed to `*.old` first.
fn replace_file(dest: &Path, data: &[u8]) -> Result<(), String> {
    if dest.exists() && std::fs::remove_file(dest).is_err() {
        let mut old = dest.as_os_str().to_owned();
        old.push(format!(".{}.old", std::process::id()));
        let old = PathBuf::from(old);
        std::fs::rename(dest, &old).map_err(|e| format!("{}: {e}", dest.display()))?;
        delete_on_reboot(&old);
    }
    std::fs::write(dest, data).map_err(|e| format!("{}: {e}", dest.display()))
}

fn create_shortcut(lnk: &Path, target: &Path, dir: &Path) -> Result<(), String> {
    // SAFETY: COM is initialized on this thread; interfaces are released on drop.
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| format!("ShellLink: {e}"))?;
        let set = |r: windows::core::Result<()>| r.map_err(|e| format!("shortcut: {e}"));
        set(link.SetPath(&HSTRING::from(target.as_os_str())))?;
        set(link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str())))?;
        set(link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0))?;
        set(link.SetDescription(&HSTRING::from(
            "NasLanManager: direct-attached NAS, notifications, NAS and UPS",
        )))?;
        // Toasts are attributed to the app through this ID.
        let store: IPropertyStore = link.cast().map_err(|e| format!("shortcut: {e}"))?;
        set(store.SetValue(&PKEY_AppUserModel_ID, &PROPVARIANT::from(plan::AUMID)))?;
        set(store.Commit())?;
        let file: IPersistFile = link.cast().map_err(|e| format!("shortcut: {e}"))?;
        set(file.Save(&HSTRING::from(lnk.as_os_str()), true))?;
    }
    Ok(())
}

/// Starts the tray program for the signed-in user, not elevated: Explorer (running as the
/// user) is asked to open it.
fn launch_manager_as_user(exe: &Path) {
    // By full path: a bare "explorer.exe" is looked up next to this (elevated) installer
    // first, e.g. in Downloads, where anyone could have put one (F13).
    let Some(explorer) = windows_dir().map(|d| d.join("explorer.exe")).filter(|p| p.is_file()) else {
        return;
    };
    let _ = Command::new(explorer).arg(exe).spawn();
}

/// %SystemRoot% from the shell's known folders (not from the environment).
fn windows_dir() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Windows, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is freed with CoTaskMemFree after copying.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Windows, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
        s.map(PathBuf::from)
    }
}

// ---------------------------------------------------------------------------------------------
// Install / update

fn install(args: &Args, l: Lang, update: Option<Option<u32>>) -> i32 {
    let title = tr(l, "安裝 NasLanManager", "Install NasLanManager");
    let mut log = Log {
        lines: Vec::new(),
        quiet: args.quiet,
    };
    let files = match payload::unpack(PAYLOAD) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            let text = tr(
                l,
                "這個安裝程式沒有包含程式檔案（開發建置）。請用 scripts\\build-installer.ps1 產生。",
                "This installer contains no program files (development build). Build it with scripts\\build-installer.ps1.",
            );
            eprintln!("{text}");
            if !args.quiet {
                message(text, title, MB_OK | MB_ICONERROR);
            }
            return 1;
        }
        Err(e) => {
            eprintln!("payload: {e}");
            if !args.quiet {
                message(&format!("payload: {e}"), title, MB_OK | MB_ICONERROR);
            }
            return 1;
        }
    };
    let dir = args.dir.clone().unwrap_or_else(default_dir);
    let entries: Option<Vec<String>> = std::fs::read_dir(&dir).ok().map(|rd| {
        rd.flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    });
    if let Some(why) = plan::check_dir(&dir, entries.as_deref()) {
        let text = format!("{}: {why}", dir.display());
        eprintln!("{text}");
        if !args.quiet {
            message(&text, title, MB_OK | MB_ICONERROR);
        }
        return 1;
    }
    if let Some(Some(pid)) = update {
        wait_for_process(pid, Duration::from_secs(15));
    }
    if update.is_none() && !args.quiet {
        let ask = match l {
            Lang::Zh => format!(
                "將安裝 NasLanManager {} 到：\n{}\n\n會註冊並啟動 Windows 服務「{}」（LocalSystem）、建立開始功能表捷徑，並在使用者登入時啟動系統匣程式。\n\n要繼續嗎？",
                plan::VERSION,
                dir.display(),
                plan::SERVICE_NAME
            ),
            Lang::En => format!(
                "NasLanManager {} will be installed to:\n{}\n\nThe Windows service \"{}\" (LocalSystem) is registered and started, a Start-menu shortcut is created and the tray program starts when users sign in.\n\nContinue?",
                plan::VERSION,
                dir.display(),
                plan::SERVICE_NAME
            ),
        };
        if !message(&ask, title, MB_YESNO | MB_ICONQUESTION) {
            return 2;
        }
    }

    match do_install(&dir, &files, &mut log, l) {
        Ok(()) => {
            let manager = dir.join(plan::MANAGER_EXE);
            if !args.quiet {
                launch_manager_as_user(&manager);
                let done = format!(
                    "{}\n\n{}",
                    tr(l, "安裝完成。", "Installation complete."),
                    log.lines.join("\n")
                );
                message(&done, title, MB_OK | MB_ICONINFORMATION);
            } else if update.is_some() {
                launch_manager_as_user(&manager);
            }
            0
        }
        Err(e) => {
            let text = format!(
                "{}\n\n{e}\n\n{}\n{}",
                tr(l, "安裝失敗。", "Installation failed."),
                tr(l, "已完成的步驟：", "Steps completed:"),
                log.lines.join("\n")
            );
            eprintln!("{text}");
            if !args.quiet {
                message(&text, title, MB_OK | MB_ICONERROR);
            }
            1
        }
    }
}

fn do_install(dir: &Path, files: &[payload::Entry], log: &mut Log, l: Lang) -> Result<(), String> {
    // 1. Stop what runs from the folder.
    if let Some(svc) = open_service(&scm()?)? {
        stop_service(&svc)?;
        log.step(tr(l, "已停止服務", "Service stopped"));
    }
    if close_tray_programs() > 0 {
        log.step(tr(l, "已關閉系統匣程式", "Tray program closed"));
    }

    // 2. Folder with system-only write access.
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    protect_dir(dir)?;
    remove_old_files(dir);
    log.step(format!(
        "{}{}",
        tr(l, "安裝資料夾：", "Install folder: "),
        dir.display()
    ));

    // 3–4. Program files and the uninstaller.
    let mut bytes = 0u64;
    for f in files {
        replace_file(&dir.join(&f.name), &f.data)?;
        bytes += f.data.len() as u64;
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let uninstaller = dir.join(plan::UNINSTALLER_EXE);
    if me != uninstaller {
        let data = std::fs::read(&me).map_err(|e| format!("{}: {e}", me.display()))?;
        bytes += data.len() as u64;
        replace_file(&uninstaller, &data)?;
    }
    log.step(match l {
        Lang::Zh => format!("已寫入 {} 個檔案", files.len() + 1),
        Lang::En => format!("{} files written", files.len() + 1),
    });

    // 5. Service.
    install_service(&dir.join(plan::SERVICE_EXE), log, l)?;

    // 6. Shortcut, autostart, uninstall entry.
    let manager = dir.join(plan::MANAGER_EXE);
    if let Some(lnk) = shortcut_path() {
        create_shortcut(&lnk, &manager, dir)?;
        log.step(tr(l, "已建立開始功能表捷徑", "Start-menu shortcut created"));
    }
    write_value(
        HKEY_LOCAL_MACHINE,
        plan::RUN_KEY,
        plan::RUN_VALUE,
        // --autostart: a user who turned "start at sign-in" off gets a process that exits.
        &RegValue::Sz(format!("{} --autostart", plan::quoted(&manager))),
    )?;
    log.step(tr(l, "已設定登入時啟動系統匣程式", "Tray program starts at sign-in"));
    for (name, value) in plan::uninstall_values(dir, bytes, &today()) {
        write_value(HKEY_LOCAL_MACHINE, plan::UNINSTALL_KEY, name, &value)?;
    }
    log.step(tr(l, "已加入「已安裝的應用程式」", "Added to Installed apps"));
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Uninstall

fn uninstall(args: &Args, l: Lang, from_temp: bool, purge: bool) -> i32 {
    let title = tr(l, "解除安裝 NasLanManager", "Uninstall NasLanManager");
    let dir = args
        .dir
        .clone()
        .or_else(|| read_sz(HKEY_LOCAL_MACHINE, plan::UNINSTALL_KEY, "InstallLocation").map(PathBuf::from))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
        })
        .unwrap_or_else(default_dir);

    // Running from inside the install folder: continue from a %TEMP% copy so the folder can be
    // removed. A fresh, uniquely named folder (not a fixed name in %TEMP%) avoids planting.
    let me = std::env::current_exe().unwrap_or_default();
    if !from_temp && me.parent() == Some(dir.as_path()) {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // %SystemRoot%\Temp (from the known-folder API, not the environment, L6) and a folder
        // that is created already unwritable for non-administrators: the copy then runs
        // elevated and must not be swapped or joined by anything (F13, M1).
        let base = windows_dir()
            .map(|w| w.join("Temp"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let tmp = base.join(format!("nlm-uninstall-{}-{nonce:x}", std::process::id()));
        let copy = tmp.join("nlm-uninstall.exe");
        if create_protected_dir(&tmp).is_ok() && std::fs::copy(&me, &copy).is_ok() {
            let mut cmd = Command::new(&copy);
            cmd.arg("--uninstall").arg("--from-temp").arg("--dir").arg(&dir);
            if args.quiet {
                cmd.arg("--quiet");
            }
            if purge {
                cmd.arg("--purge-data");
            }
            if let Some(Lang::En) = args.lang {
                cmd.arg("--lang").arg("en");
            }
            // The copy shows the questions; let it take the foreground from us.
            // SAFETY: plain call.
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
            }
            if cmd.spawn().is_ok() {
                return 0;
            }
        }
    }
    if from_temp {
        // Let the copy in the install folder exit; clean up the temp copy at the next restart.
        std::thread::sleep(Duration::from_millis(500));
        delete_on_reboot(&me);
        if let Some(p) = me.parent() {
            delete_on_reboot(p);
        }
    }

    if !args.quiet {
        let ask = tr(
            l,
            "要解除安裝 NasLanManager 嗎？\n\n服務、系統匣程式、捷徑與程式檔案都會移除。",
            "Uninstall NasLanManager?\n\nThe service, tray program, shortcut and program files are removed.",
        );
        if !message(ask, title, MB_YESNO | MB_ICONQUESTION) {
            return 2;
        }
    }
    let data = data_dir();
    let purge = purge
        || (!args.quiet
            && data.as_ref().is_some_and(|d| d.exists())
            && message(
                tr(
                    l,
                    "也要刪除通知歷史、設定與資料庫金鑰嗎？\n\n選「否」會保留，重新安裝後可以繼續使用。",
                    "Also delete the notification history, settings and database key?\n\nChoose No to keep them for a later reinstall.",
                ),
                title,
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ));

    let mut log = Log {
        lines: Vec::new(),
        quiet: args.quiet,
    };
    let mut errors = Vec::new();
    if close_tray_programs() > 0 {
        log.step(tr(l, "已關閉系統匣程式", "Tray program closed"));
    }
    // Undo the service's network changes (ICS, static address, firewall rule, NetNat) while its
    // executable is still there; it reads the journal in %ProgramData%\NasLanManager.
    let svc_exe = dir.join(plan::SERVICE_EXE);
    if svc_exe.is_file() {
        let mut cmd = Command::new(&svc_exe);
        cmd.arg("--revert-network");
        // A console program: no window flashing up.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        match cmd.output() {
            Ok(o) if o.status.success() => {
                let text = String::from_utf8_lossy(&o.stdout);
                if !text.contains("nothing to undo") {
                    log.step(format!(
                        "{}\n{}",
                        tr(l, "已還原網路設定：", "Network changes undone:"),
                        text.trim()
                    ));
                }
            }
            Ok(o) => errors.push(format!(
                "{}{}",
                tr(l, "還原網路設定失敗：", "Undoing network changes failed: "),
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => errors.push(format!("{}: {e}", svc_exe.display())),
        }
    }
    if let Err(e) = remove_service(&mut log, l) {
        errors.push(e);
    }
    // SAFETY: plain registry calls; missing keys are fine.
    unsafe {
        let _ = RegDeleteKeyValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(plan::RUN_KEY),
            &HSTRING::from(plan::RUN_VALUE),
        );
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(plan::UNINSTALL_KEY));
        // Written by the tray program for the toast identity (this user only).
        let _ = RegDeleteTreeW(
            HKEY_CURRENT_USER,
            &HSTRING::from(format!(r"Software\Classes\AppUserModelId\{}", plan::AUMID)),
        );
    }
    if let Some(lnk) = shortcut_path() {
        let _ = std::fs::remove_file(lnk);
    }
    log.step(tr(l, "已移除捷徑與登錄項目", "Shortcut and registry entries removed"));

    // Only our own files; anything else in the folder stays.
    let mut pending = false;
    for name in plan::KNOWN_FILES {
        let p = dir.join(name);
        if p.exists() && std::fs::remove_file(&p).is_err() {
            delete_on_reboot(&p);
            pending = true;
        }
    }
    remove_old_files(&dir);
    if std::fs::remove_dir(&dir).is_err() && dir.exists() {
        delete_on_reboot(&dir);
        pending = true;
    }
    log.step(if pending {
        tr(
            l,
            "部分檔案使用中，將在重新開機後刪除",
            "Some files are in use and will be deleted after a restart",
        )
    } else {
        tr(l, "已刪除程式檔案", "Program files deleted")
    });

    if purge {
        if let Some(d) = data.filter(|d| d.exists()) {
            match std::fs::remove_dir_all(&d) {
                Ok(()) => log.step(tr(l, "已刪除資料資料夾", "Data folder deleted")),
                Err(e) => errors.push(format!("{}: {e}", d.display())),
            }
        }
    } else if data.is_some_and(|d| d.exists()) {
        log.step(tr(l, "已保留資料資料夾", "Data folder kept"));
    }

    let ok = errors.is_empty();
    if !args.quiet {
        let head = if ok {
            tr(l, "已解除安裝 NasLanManager。", "NasLanManager has been uninstalled.")
        } else {
            tr(l, "解除安裝時發生錯誤：", "Uninstall finished with errors:")
        };
        let text = format!("{head}\n\n{}\n{}", errors.join("\n"), log.lines.join("\n"));
        message(
            text.trim(),
            title,
            MB_OK | if ok { MB_ICONINFORMATION } else { MB_ICONWARNING },
        );
    } else {
        for e in &errors {
            eprintln!("{e}");
        }
    }
    if ok {
        0
    } else {
        1
    }
}
