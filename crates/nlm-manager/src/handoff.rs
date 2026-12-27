//! Files exchanged with the elevated `nlm-cli`: the configuration to apply (with passwords
//! and tokens in clear text) and the CLI's `--result`.
//!
//! They live in `%LOCALAPPDATA%\NasLanManager[-dev]` (known-folder API), not in `%TEMP%`,
//! which can point at a folder other accounts read, list or change. The configuration file
//! additionally carries its own protected DACL from the moment it exists, and is deleted by
//! Windows when this process ends, however it ends.

use crate::text::{tr, Lang};
use std::path::{Path, PathBuf};
use windows::core::{GUID, HSTRING, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_INVALID_PARAMETER, FILETIME, GENERIC_WRITE, HANDLE, HLOCAL, STILL_ACTIVE,
};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{
    IsWellKnownSid, WinBuiltinAdministratorsSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle, WriteFile,
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TEMPORARY, FILE_DISPOSITION_INFO, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

const PREFIX: &str = "nlm-apply-";

/// A handle closed on drop.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a valid handle this value owns.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A folder from the known-folder API, not the (user-changeable) environment.
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: the returned string is copied, then freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const std::ffi::c_void));
        s.map(PathBuf::from)
    }
}

fn folder_path(dev: bool) -> Option<PathBuf> {
    known_folder(&FOLDERID_LocalAppData).map(|d| d.join(if dev { "NasLanManager-dev" } else { "NasLanManager" }))
}

/// The folder for these files, created when missing. There is no fallback to `%TEMP%`.
pub fn folder(dev: bool, lang: Lang) -> Result<PathBuf, String> {
    let dir = folder_path(dev).ok_or(tr(
        lang,
        "無法取得本機應用程式資料的資料夾",
        "The local application data folder is not available",
    ))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// A new file name: this process and the time, which [`clean_up`] reads back.
pub fn new_path(dir: &Path, ext: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!("{PREFIX}{}-{nanos}.{ext}", std::process::id()))
}

/// A file with secrets for the elevated CLI. Only the current user, SYSTEM and
/// Administrators (UAC may use another administrator's account) can open it. The handle
/// stays open: until it is dropped others can only read the file, not change, rename or
/// replace it, and closing it deletes the file, also when this process crashes or is ended.
pub struct SecretFile {
    path: PathBuf,
    _handle: Owned,
}

impl SecretFile {
    pub fn create(dir: &Path, data: &[u8]) -> Result<Self, String> {
        let path = new_path(dir, "json");
        Self::create_at(&path, data).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn create_at(path: &Path, data: &[u8]) -> std::io::Result<Self> {
        let sid = nlm_ipc::pipe::current_user_sid()?;
        let sddl = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{sid})");
        let mut sa = nlm_ipc::pipe::SecurityAttributes::from_sddl(&sddl)?;
        // SAFETY: the name and `sa` (the same Win32 structure in both bindings) outlive the
        // call; the handle is owned by the returned value.
        let handle = unsafe {
            CreateFileW(
                &HSTRING::from(path.as_os_str()),
                GENERIC_WRITE.0 | DELETE.0,
                FILE_SHARE_READ,
                Some(sa.as_mut_ptr().cast::<SECURITY_ATTRIBUTES>().cast_const()),
                // A new file only: nothing planted at this name is opened or followed.
                CREATE_NEW,
                FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }?;
        let file = Self {
            path: path.to_path_buf(),
            _handle: Owned(handle),
        };
        let mut written = 0u32;
        // SAFETY: a synchronous write on the handle just opened.
        unsafe { WriteFile(handle, Some(data), Some(&mut written), None) }?;
        if written as usize != data.len() {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        Ok(file)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The process id and time (Unix nanoseconds) in a name exactly as [`new_path`] makes it.
fn parse_name(name: &str) -> Option<(u32, u128)> {
    let rest = name.strip_prefix(PREFIX)?;
    let rest = rest.strip_suffix(".json").or_else(|| rest.strip_suffix(".txt"))?;
    let (pid, nanos) = rest.split_once('-')?;
    let (p, n) = (pid.parse::<u32>().ok()?, nanos.parse::<u128>().ok()?);
    // Refuses "+1", "01" and the like.
    (p.to_string() == pid && n.to_string() == nanos).then_some((p, n))
}

/// What runs under a process id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Process {
    None,
    /// Started at this time (Unix nanoseconds).
    Started(u128),
    /// Something this user cannot query.
    Unknown,
}

fn process(pid: u32) -> Process {
    // SAFETY: plain Win32 calls with valid out pointers; the handle is closed on drop.
    unsafe {
        let h = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => Owned(h),
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Process::None,
            Err(_) => return Process::Unknown,
        };
        let mut code = 0u32;
        // An ended process stays openable while others hold a handle to it.
        if GetExitCodeProcess(h.0, &mut code).is_ok() && code != STILL_ACTIVE.0 as u32 {
            return Process::None;
        }
        let (mut created, mut exited) = (FILETIME::default(), FILETIME::default());
        let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
        if GetProcessTimes(h.0, &mut created, &mut exited, &mut kernel, &mut user).is_err() {
            return Process::Unknown;
        }
        let ticks = (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64;
        // FILETIME counts 100 ns from 1601.
        Process::Started(ticks.saturating_sub(116_444_736_000_000_000) as u128 * 100)
    }
}

/// Whether the control center that made this file is gone. A process that started after the
/// file was made only reuses the id. When in doubt the file is kept.
fn is_left_over(name: &str, process: impl Fn(u32) -> Process) -> bool {
    let Some((pid, made)) = parse_name(name) else {
        return false;
    };
    match process(pid) {
        Process::None => true,
        Process::Started(at) => at > made,
        Process::Unknown => false,
    }
}

/// Deletes files a control center left behind: in its own folder, and in `%TEMP%`, where
/// earlier versions put them. Failures are ignored; the next start tries again.
pub fn clean_up(dev: bool) {
    let dirs = [folder_path(dev), Some(std::env::temp_dir())];
    for dir in dirs.into_iter().flatten() {
        clean_folder(&dir);
    }
}

fn clean_folder(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_name().to_str().is_some_and(|n| is_left_over(n, process)) {
            let _ = delete_own_file(&e.path());
        }
    }
}

/// Deletes a regular file of this user (or of Administrators: written by the elevated CLI).
/// Checked and deleted through one handle, so nothing can be swapped in between. Fails for
/// a [`SecretFile`] still in use, which does not share deletion.
fn delete_own_file(path: &Path) -> windows::core::Result<()> {
    // SAFETY: valid name and out pointers; the handle is closed on drop.
    unsafe {
        let file = Owned(CreateFileW(
            &HSTRING::from(path.as_os_str()),
            DELETE.0 | READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            // A link itself, not its target.
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )?);
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        GetFileInformationByHandle(file.0, &mut info)?;
        if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
            || !is_ours(file.0)
        {
            return Ok(());
        }
        let gone = FILE_DISPOSITION_INFO { DeleteFile: true };
        SetFileInformationByHandle(
            file.0,
            FileDispositionInfo,
            &gone as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&gone) as u32,
        )
    }
}

/// Whether the file belongs to this user or to Administrators. Any failure counts as "no".
fn is_ours(file: HANDLE) -> bool {
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the out pointers are valid; `owner` points into `sd` and is only used before
    // `sd` is freed.
    unsafe {
        let r = GetSecurityInfo(
            file,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        );
        if r.is_err() {
            return false;
        }
        let ours = nlm_ipc::pipe::current_user_sid().is_ok_and(|user| is_owner_ours(owner, &user));
        LocalFree(Some(HLOCAL(sd.0)));
        ours
    }
}

/// Whether `owner` is `user` (a SID as text) or Administrators.
///
/// # Safety
/// `owner` must be null or point at a valid SID.
unsafe fn is_owner_ours(owner: PSID, user: &str) -> bool {
    !owner.is_invalid()
        && (IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool() || sid_text(owner).as_deref() == Some(user))
}

/// # Safety
/// `sid` must point at a valid SID.
unsafe fn sid_text(sid: PSID) -> Option<String> {
    let mut text = PWSTR::null();
    ConvertSidToStringSidW(sid, &mut text).ok()?;
    let s = text.to_string().ok();
    LocalFree(Some(HLOCAL(text.0 as *mut std::ffi::c_void)));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::ERROR_FILE_EXISTS;
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSidToSidW, GetNamedSecurityInfoW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::DACL_SECURITY_INFORMATION;

    /// A folder of this test's own, removed at the end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("nlm-handoff-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }

        fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Asks until it holds, at most 10 s: a virus scanner may hold a file open for a moment.
    fn within_10s(mut done: impl FnMut() -> bool) -> bool {
        (0..200).any(|_| {
            done() || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                false
            }
        })
    }

    fn dacl(path: &Path) -> String {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid name and out pointer; the descriptor is freed.
        unsafe {
            GetNamedSecurityInfoW(
                &HSTRING::from(path.as_os_str()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                &mut sd,
            )
            .ok()
            .unwrap();
            let s = dacl_text(sd);
            LocalFree(Some(HLOCAL(sd.0)));
            s
        }
    }

    /// # Safety
    /// `sd` must point at a valid security descriptor.
    unsafe fn dacl_text(sd: PSECURITY_DESCRIPTOR) -> String {
        let mut text = PWSTR::null();
        // SAFETY: valid descriptor and out pointer; the string is freed.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
            .unwrap();
            let s = text.to_string().unwrap();
            LocalFree(Some(HLOCAL(text.0 as *mut std::ffi::c_void)));
            s
        }
    }

    /// `sddl` the way Windows writes it: some accounts get an alias instead of their SID
    /// (the built-in Administrator, RID 500, is `LA`).
    fn canonical(sddl: &str) -> String {
        let sa = nlm_ipc::pipe::SecurityAttributes::from_sddl(sddl).unwrap();
        // SAFETY: the descriptor lives as long as `sa`.
        unsafe { dacl_text(PSECURITY_DESCRIPTOR(sa.descriptor())) }
    }

    fn with_sid<T>(sid: &str, f: impl FnOnce(PSID) -> T) -> T {
        let mut p = PSID::default();
        // SAFETY: valid text and out pointer; the SID is freed after its last use.
        unsafe {
            ConvertStringSidToSidW(&HSTRING::from(sid), &mut p).unwrap();
            let r = f(p);
            LocalFree(Some(HLOCAL(p.0)));
            r
        }
    }

    /// The DACL comparison also holds when run as the built-in Administrator.
    #[test]
    fn canonical_text_uses_the_alias_of_an_account() {
        // "LA" is understood in place of a SID here too.
        let sid = with_sid("LA", |p| unsafe { sid_text(p) }).unwrap();
        assert!(sid.starts_with("S-1-5-21-") && sid.ends_with("-500"), "{sid}");
        let plain = format!("D:P(A;;FA;;;SY)(A;;FA;;;{sid})");
        let alias = "D:P(A;;FA;;;SY)(A;;FA;;;LA)";
        assert_ne!(plain, alias);
        assert_eq!(canonical(&plain), canonical(alias));
    }

    #[test]
    fn only_the_user_and_administrators_count_as_the_owner() {
        let user = "S-1-5-21-1-2-3-1001";
        let ours = |owner: &str| with_sid(owner, |p| unsafe { is_owner_ours(p, user) });
        assert!(ours(user));
        assert!(ours("S-1-5-32-544"), "Administrators");
        assert!(!ours("S-1-5-18"), "SYSTEM");
        assert!(!ours("S-1-5-21-1-2-3-1002"), "another user");
        assert!(!ours("S-1-5-21-1-2-3-10011"), "another user");
        assert!(!ours("S-1-5-32-545"), "Users");
        assert!(!unsafe { is_owner_ours(PSID::default(), user) }, "no owner");
    }

    /// The descriptor read back from the disk: protected (nothing inherited from the
    /// folder) and these three accounts only.
    #[test]
    fn only_the_user_system_and_administrators_may_open_it() {
        let d = Dir::new("dacl");
        let f = SecretFile::create(&d.0, b"secret").unwrap();
        let sid = nlm_ipc::pipe::current_user_sid().unwrap();
        assert_eq!(
            dacl(f.path()),
            canonical(&format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{sid})"))
        );
    }

    /// While it exists it can be read the way nlm-cli reads it, but not changed, deleted or
    /// renamed, nor can its folder; it is gone once dropped.
    #[test]
    fn others_can_only_read_it_and_it_goes_with_its_handle() {
        let d = Dir::new("share");
        let sub = d.0.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let f = SecretFile::create(&sub, b"secret").unwrap();
        let p = f.path().to_path_buf();
        assert!(std::fs::symlink_metadata(&p).unwrap().is_file());
        assert_eq!(std::fs::read(&p).unwrap(), b"secret");
        assert!(std::fs::write(&p, b"other").is_err());
        assert!(std::fs::remove_file(&p).is_err());
        assert!(std::fs::rename(&p, sub.join("moved")).is_err());
        assert!(std::fs::rename(&sub, d.0.join("moved")).is_err());
        assert!(delete_own_file(&p).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"secret");
        drop(f);
        assert!(within_10s(|| !p.exists()));
    }

    #[test]
    fn an_existing_file_is_neither_opened_nor_deleted() {
        let d = Dir::new("new");
        let p = d.0.join("planted.json");
        std::fs::write(&p, b"planted").unwrap();
        let e = SecretFile::create_at(&p, b"secret").err().unwrap();
        assert_eq!(e.raw_os_error(), Some(ERROR_FILE_EXISTS.to_hresult().0));
        assert_eq!(std::fs::read(&p).unwrap(), b"planted");
    }

    /// Not a test by itself: the process that `a_killed_process_leaves_no_file` ends.
    #[test]
    fn child_holding_a_file() {
        let Some(dir) = std::env::var_os("NLM_TEST_HANDOFF_DIR") else {
            return;
        };
        let _f = SecretFile::create(Path::new(&dir), b"secret").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[test]
    fn a_killed_process_leaves_no_file() {
        let d = Dir::new("kill");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "handoff::tests::child_holding_a_file"])
            .env("NLM_TEST_HANDOFF_DIR", &d.0)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let wait = |want: usize| {
            (0..300).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(100));
                d.names().len() == want
            })
        };
        let appeared = wait(1);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(appeared);
        assert!(wait(0), "{:?}", d.names());
    }

    #[test]
    fn only_exact_names_are_recognized() {
        let made = new_path(Path::new("x"), "json");
        let (pid, nanos) = parse_name(made.file_name().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(pid, std::process::id());
        assert!(nanos > 0);
        assert_eq!(parse_name("nlm-apply-12-34.txt"), Some((12, 34)));
        for n in [
            "",
            "nlm-apply-",
            "nlm-apply-.json",
            "nlm-apply-12.json",
            "nlm-apply-12-.json",
            "nlm-apply--34.json",
            "nlm-apply-12-34",
            "nlm-apply-12-34.json.bak",
            "nlm-apply-12-34.jsonx",
            "nlm-apply-12-34-56.json",
            "nlm-apply-+12-34.json",
            "nlm-apply-012-34.json",
            "nlm-apply-12-034.json",
            "nlm-apply-12-3a.json",
            "nlm-apply-4294967296-34.json",
            "nlm-apply-12-999999999999999999999999999999999999999999.json",
            "NLM-APPLY-12-34.json",
            "my-nlm-apply-12-34.json",
        ] {
            assert_eq!(parse_name(n), None, "{n}");
        }
    }

    /// A running control center keeps its files; an id reused by a later process does not.
    #[test]
    fn files_of_a_running_process_are_kept() {
        let n = "nlm-apply-12-1000.json";
        assert!(is_left_over(n, |_| Process::None));
        assert!(!is_left_over(n, |_| Process::Started(999)));
        assert!(is_left_over(n, |_| Process::Started(1001)));
        assert!(!is_left_over(n, |_| Process::Unknown));
        assert!(!is_left_over("other.json", |_| Process::None));
    }

    #[test]
    fn processes_are_told_apart() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        match process(std::process::id()) {
            Process::Started(at) => assert!(at <= now && now - at < 3_600_000_000_000, "{at} {now}"),
            p => panic!("{p:?}"),
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child.wait().unwrap();
        // Ended, but `child` still holds a handle to it.
        assert_eq!(process(child.id()), Process::None);
    }

    /// Only left-over regular files with an exact name go: not those of this running
    /// process, other names, folders or what a link points at.
    #[test]
    fn clean_up_deletes_nothing_else() {
        let d = Dir::new("clean");
        let me = std::process::id();
        let own = new_path(&d.0, "txt");
        let own = own.file_name().unwrap().to_str().unwrap().to_string();
        // Made before this process started: its id was reused.
        let reused = format!("nlm-apply-{me}-1000.json");
        // Far above the process ids Windows gives out.
        let (gone, gone_txt) = ("nlm-apply-4294967293-1.json", "nlm-apply-4294967293-1.txt");
        let keep = ["keep.json", "nlm-apply-4294967293-1.json.bak", "nlm-apply-x-1.json"];
        for n in [own.as_str(), &reused, gone, gone_txt].into_iter().chain(keep) {
            std::fs::write(d.0.join(n), b"x").unwrap();
        }
        let folder = "nlm-apply-4294967293-2.json";
        std::fs::create_dir(d.0.join(folder)).unwrap();
        let in_use = SecretFile::create(&d.0, b"secret").unwrap();
        // Needs developer mode or an elevated process.
        let link = "nlm-apply-4294967293-3.json";
        let linked = std::os::windows::fs::symlink_file(d.0.join("keep.json"), d.0.join(link)).is_ok();
        if !linked {
            eprintln!("no right to create symbolic links: that part is not tested");
        }

        let mut want: Vec<String> = keep.iter().map(|s| s.to_string()).collect();
        want.extend([own, folder.to_string()]);
        want.push(in_use.path().file_name().unwrap().to_str().unwrap().to_string());
        if linked {
            want.push(link.to_string());
        }
        want.sort();
        // Once: a second pass could hide files the first one missed.
        clean_folder(&d.0);
        within_10s(|| d.names() == want);
        assert_eq!(d.names(), want);
        assert_eq!(std::fs::read(d.0.join("keep.json")).unwrap(), b"x");
    }

    #[test]
    fn a_missing_folder_is_ignored() {
        clean_folder(Path::new(r"C:\nlm-handoff-no-such-folder"));
    }
}
