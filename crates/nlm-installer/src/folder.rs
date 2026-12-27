//! The install folder: created or taken over with its final permissions, then held open.
//!
//! The service runs from here as LocalSystem, so only administrators may be able to change the
//! folder. Everything is read and set through one handle that does not follow links and does not
//! let the folder be renamed, so the folder that was checked is the one that is written to.

use crate::plan::{self, Access, Ace, Existing};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    GetAce, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FileAttributeTagInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_MODE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};

/// A security descriptor made from SDDL.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(sddl: &str) -> Result<Self, String> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid string and out pointer; freed in drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut sd, None)
        }
        .map_err(|e| format!("SDDL: {e}"))?;
        Ok(Self(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows for this value.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

/// Creates `dir` with the permissions already on it, in the creating call (M1). Fails if it
/// exists.
pub fn create_protected(dir: &Path, sddl: &str) -> Result<(), String> {
    let sd = Descriptor::new(sddl)?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0 .0,
        bInheritHandle: false.into(),
    };
    // SAFETY: the descriptor outlives the call.
    unsafe { CreateDirectoryW(&HSTRING::from(dir.as_os_str()), Some(&sa)) }
        .map_err(|e| format!("{}: {e}", dir.display()))
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: handle owned by this guard.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open(dir: &Path, access: u32, share: FILE_SHARE_MODE) -> Result<Handle, String> {
    // SAFETY: valid path; the handle is owned by the guard.
    unsafe {
        CreateFileW(
            &HSTRING::from(dir.as_os_str()),
            access,
            share,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map(Handle)
    .map_err(|e| format!("{}: {e}", dir.display()))
}

/// The install folder, checked and protected. Until this is dropped the folder and the
/// folders above it cannot be renamed or deleted; creating and renaming files in it works.
pub struct Held {
    handle: Handle,
    path: PathBuf,
}

impl Held {
    /// Where the folder really is: links in the folders above are resolved, so changing one of
    /// them does not lead later writes elsewhere.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn open(dir: &Path, set_owner: bool) -> Result<Self, String> {
        let mut access = FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0 | WRITE_DAC.0;
        if set_owner {
            access |= WRITE_OWNER.0;
        }
        // Not sharing delete access is what blocks renaming; it also fails if someone already
        // has the folder open for that. Write access is shared because Windows itself opens
        // the folder that way when a file in it is renamed.
        let handle = open(dir, access, FILE_SHARE_READ | FILE_SHARE_WRITE)?;
        let mut buf = vec![0u16; 32_768];
        // SAFETY: valid handle and buffer.
        let n = unsafe { GetFinalPathNameByHandleW(handle.0, &mut buf, FILE_NAME_NORMALIZED) } as usize;
        let path = buf
            .get(..n)
            .filter(|p| !p.is_empty())
            .and_then(|p| plan::local_path(&String::from_utf16_lossy(p)))
            .ok_or_else(|| format!("{}: the folder must be on a local drive", dir.display()))?;
        Ok(Self { handle, path })
    }

    fn is_link(&self) -> Result<bool, String> {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: the buffer is the structure this information class fills.
        unsafe {
            GetFileInformationByHandleEx(
                self.handle.0,
                FileAttributeTagInfo,
                (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        }
        .map_err(|e| format!("{}: {e}", self.path.display()))?;
        // 0x20000000: the tag stands for another name (symbolic link, junction).
        Ok(info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && info.ReparseTag & 0x2000_0000 != 0)
    }

    fn access(&self) -> Result<Access, String> {
        let mut owner = PSID::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid handle and out pointers; owner and dacl point into sd, freed below.
        unsafe {
            GetSecurityInfo(
                self.handle.0,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                Some(&mut dacl),
                None,
                Some(&mut sd),
            )
            .ok()
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
            let _sd = Descriptor(sd);
            let aces = if dacl.is_null() {
                None
            } else {
                let mut aces = Vec::new();
                for i in 0..u32::from((*dacl).AceCount) {
                    let mut p: *mut c_void = std::ptr::null_mut();
                    GetAce(dacl, i, &mut p).map_err(|e| format!("DACL: {e}"))?;
                    let header = *p.cast::<ACE_HEADER>();
                    // Allow (0) and deny (1) entries have the same layout; others are only
                    // reported by type.
                    let (mask, sid) = if header.AceType <= 1 {
                        let ace = p.cast::<ACCESS_ALLOWED_ACE>();
                        let sid = std::ptr::addr_of_mut!((*ace).SidStart);
                        ((*ace).Mask, sid_text(PSID(sid.cast()))?)
                    } else {
                        (0, String::new())
                    };
                    aces.push(Ace {
                        kind: header.AceType,
                        flags: header.AceFlags,
                        mask,
                        sid,
                    });
                }
                Some(aces)
            };
            Ok(Access {
                owner: sid_text(owner)?,
                aces,
            })
        }
    }

    /// Sets the DACL, and the owner if `sddl` names one: an owner can always change the DACL.
    fn protect(&self, sddl: &str) -> Result<(), String> {
        let sd = Descriptor::new(sddl)?;
        let mut present = false.into();
        let mut defaulted = false.into();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut owner = PSID::default();
        let mut owner_defaulted = false.into();
        // SAFETY: valid descriptor and handle; dacl and owner point into the descriptor.
        unsafe {
            GetSecurityDescriptorDacl(sd.0, &mut present, &mut dacl, &mut defaulted)
                .and_then(|_| GetSecurityDescriptorOwner(sd.0, &mut owner, &mut owner_defaulted))
                .map_err(|e| format!("DACL: {e}"))?;
            let mut what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
            if !owner.0.is_null() {
                what |= OWNER_SECURITY_INFORMATION;
            }
            SetSecurityInfo(
                self.handle.0,
                SE_FILE_OBJECT,
                what,
                (!owner.0.is_null()).then_some(owner),
                None,
                Some(dacl),
                None,
            )
        }
        .ok()
        .map_err(|e| format!("{}: {e}", self.path.display()))
    }

    /// Fails while anyone has the folder open with the right to add files: permissions are
    /// checked when a handle is opened, so such a handle would outlive the new ones.
    /// (A handle opened with the right to change permissions is not detected by this.)
    fn no_open_writers(&self) -> Result<(), String> {
        open(&self.path, FILE_LIST_DIRECTORY.0, FILE_SHARE_READ).map(drop)
    }

    fn existing(&self) -> Result<Option<Existing>, String> {
        let mut found = plan::read_existing(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        if let Some(e) = &mut found {
            e.link |= self.is_link()?;
        }
        Ok(found)
    }

    fn check_content(&self) -> Result<(), String> {
        match plan::recheck_dir(&self.path, self.existing()?.as_ref()) {
            None => Ok(()),
            Some(why) => Err(format!("{}: {why}", self.path.display())),
        }
    }
}

fn sid_text(sid: PSID) -> Result<String, String> {
    let mut p = PWSTR::null();
    // SAFETY: the caller passes a valid SID; the string is copied, then freed.
    unsafe {
        ConvertSidToStringSidW(sid, &mut p).map_err(|e| format!("SID: {e}"))?;
        let s = p.to_string().map_err(|e| format!("SID: {e}"));
        let _ = LocalFree(Some(HLOCAL(p.0.cast())));
        s
    }
}

/// Why the folder was not taken.
#[derive(Debug)]
pub struct Refused {
    pub why: String,
    /// The folder's permissions may have been replaced already.
    pub changed: bool,
}

/// Creates the install folder, or takes over an existing installation, and holds it.
/// `registered`: this is the folder of the installation recorded in HKLM.
///
/// - missing: created with its permissions
/// - empty: removed and created again. Its permissions cannot just be replaced, because
///   whoever could write to it may still have it open.
/// - not empty: only an existing installation nobody but administrators can change
///   (`plan::check_access`; for the registered one a personal owner is corrected instead)
///
/// Not covered: an owner corrected this way may still hold a handle with the right to change
/// permissions, and folders above this one that others can rename once this is dropped.
pub fn take(dir: &Path, registered: bool, sddl: &str) -> Result<Held, Refused> {
    let before = |why: String| Refused { why, changed: false };
    let after = |why: String| Refused { why, changed: true };
    let mut fresh = true;
    if let Err(e) = create_protected(dir, sddl) {
        match plan::read_existing(dir).map_err(|r| before(format!("{}: {r}", dir.display())))? {
            None => return Err(before(e)),
            Some(x) if !x.link && x.entries.is_empty() => {
                std::fs::remove_dir(dir)
                    .map_err(|r| before(format!("{}: the empty folder is in use: {r}", dir.display())))?;
                create_protected(dir, sddl)
                    .map_err(|r| before(format!("{r} (the empty folder that was there was removed)")))?;
            }
            Some(_) => fresh = false,
        }
    }
    let held = Held::open(dir, sddl.starts_with("O:")).map_err(before)?;
    // Also for a folder created just now: it may have been exchanged before it was opened.
    held.check_content().map_err(before)?;
    let access = held.access().map_err(before)?;
    if let Some(why) = plan::check_access(&access, registered && !fresh) {
        return Err(before(format!("{}: {why}", held.path.display())));
    }
    held.protect(sddl).map_err(after)?;
    held.no_open_writers().map_err(after)?;
    held.check_content().map_err(after)?;
    Ok(held)
}

/// Not elevated these run as the owner of the folders; elevated (CI) the owner is
/// Administrators, and the inherited permissions of the user make the difference.
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_SHARE_DELETE};

    /// The real one without the owner, which only an administrator can set.
    fn sddl() -> &'static str {
        plan::INSTALL_DIR_SDDL.strip_prefix("O:BA").unwrap()
    }

    /// A folder of its own per test, removed at the end.
    struct Base(PathBuf);

    impl Base {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("nlm-folder-{}-{n}", std::process::id()));
            std::fs::create_dir(&p).unwrap();
            Self(p)
        }
        fn app(&self) -> PathBuf {
            self.0.join("app")
        }
    }

    impl Drop for Base {
        fn drop(&mut self) {
            // The tests run without administrator rights: make the folder deletable again.
            if let Ok(h) = Held::open(&self.app(), false) {
                let _ = h.protect("D:P(A;OICI;FA;;;WD)");
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn installed(dir: &Path) {
        std::fs::write(dir.join(plan::SERVICE_EXE), b"x").unwrap();
    }

    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success());
    }

    /// Only the owner may differ from what the installer accepts.
    fn protected(h: &Held) -> bool {
        plan::check_access(&h.access().unwrap(), true).is_none()
    }

    #[test]
    fn new_folder_is_protected_and_held() {
        let b = Base::new();
        let h = take(&b.app(), true, sddl());
        // Not elevated, the owner of a new folder is this user: refused, as nothing else would
        // tell it from an exchanged one.
        match h {
            Ok(h) => assert!(protected(&h)),
            Err(e) => assert!(!e.changed && e.why.contains("owner"), "{e:?}"),
        }
        let h = Held::open(&b.app(), false).unwrap();
        assert!(protected(&h));
        assert!(std::fs::rename(b.app(), b.0.join("moved")).is_err());
        assert!(std::fs::rename(&b.0, b.0.with_extension("moved")).is_err());
    }

    #[test]
    fn files_can_be_written_and_renamed_while_held() {
        let b = Base::new();
        std::fs::create_dir(b.app()).unwrap();
        let h = Held::open(&b.app(), false).unwrap();
        installed(h.path());
        std::fs::rename(h.path().join(plan::SERVICE_EXE), h.path().join("nlm-service.exe.1.old")).unwrap();
        installed(h.path());
        std::fs::remove_file(h.path().join(plan::SERVICE_EXE)).unwrap();
    }

    #[test]
    fn folder_others_can_write_to_is_refused_unchanged() {
        let b = Base::new();
        std::fs::create_dir(b.app()).unwrap();
        installed(&b.app());
        let h = Held::open(&b.app(), false).unwrap();
        h.protect("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;BU)")
            .unwrap();
        let old = h.access().unwrap();
        drop(h);
        for registered in [false, true] {
            let e = take(&b.app(), registered, sddl()).err().unwrap();
            assert!(!e.changed, "{e:?}");
        }
        assert_eq!(Held::open(&b.app(), false).unwrap().access().unwrap(), old);
    }

    /// v0.1.0 to v0.1.4 did not set the owner: updating such an installation works when it is
    /// the registered one.
    #[test]
    fn registered_installation_is_taken_over() {
        let b = Base::new();
        std::fs::create_dir(b.app()).unwrap();
        installed(&b.app());
        Held::open(&b.app(), false).unwrap().protect(sddl()).unwrap();
        let h = take(&b.app(), true, sddl()).unwrap();
        assert!(protected(&h));
        assert_eq!(h.existing().unwrap().unwrap().entries.len(), 1);
    }

    #[test]
    fn open_writer_is_detected() {
        let b = Base::new();
        std::fs::create_dir(b.app()).unwrap();
        installed(&b.app());
        let all = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let writer = open(&b.app(), FILE_ADD_FILE.0, all).unwrap();
        Held::open(&b.app(), false).unwrap().protect(sddl()).unwrap();
        let e = take(&b.app(), true, sddl()).err().unwrap();
        assert!(e.changed, "{e:?}");
        drop(writer);
        assert!(take(&b.app(), true, sddl()).is_ok());
    }

    /// A handle with the right to change permissions, opened before, must not reach the new
    /// folder.
    #[test]
    fn empty_folder_is_replaced() {
        let b = Base::new();
        std::fs::create_dir(b.app()).unwrap();
        let all = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let old = Held {
            handle: open(&b.app(), READ_CONTROL.0 | WRITE_DAC.0, all).unwrap(),
            path: b.app(),
        };
        let _ = take(&b.app(), false, sddl());
        let _ = old.protect("D:P(A;OICI;FA;;;WD)");
        if b.app().exists() {
            assert!(protected(&Held::open(&b.app(), false).unwrap()));
        }
    }

    #[test]
    fn empty_folder_in_use_is_refused() {
        let b = Base::new();
        std::fs::create_dir(b.app()).unwrap();
        let _user = open(&b.app(), FILE_LIST_DIRECTORY.0, FILE_SHARE_READ | FILE_SHARE_WRITE).unwrap();
        let e = take(&b.app(), false, sddl()).err().unwrap();
        assert!(!e.changed && e.why.contains("in use"), "{e:?}");
    }

    /// Creating fails here because of the descriptor, before and after the removal.
    #[test]
    fn removed_empty_folder_is_reported() {
        let b = Base::new();
        std::fs::create_dir(b.app()).unwrap();
        let e = take(&b.app(), false, "not a descriptor").err().unwrap();
        assert!(!b.app().exists());
        assert!(!e.changed && e.why.contains("was removed"), "{e:?}");
    }

    #[test]
    fn links() {
        let b = Base::new();
        let real = b.0.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::create_dir(real.join("sub")).unwrap();
        // The folder itself.
        junction(&b.app(), &real);
        assert!(Held::open(&b.app(), false).unwrap().is_link().unwrap());
        let e = take(&b.app(), true, sddl()).err().unwrap();
        assert!(!e.changed && e.why.contains("link"), "{e:?}");
        // One above it: later writes use the real place.
        let h = Held::open(&b.app().join("sub"), false).unwrap();
        assert!(h.path().ends_with(r"real\sub"), "{}", h.path().display());
        drop(h);
        std::fs::remove_dir(b.app()).unwrap();
    }
}
