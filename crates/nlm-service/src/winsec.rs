//! Windows security helpers: DPAPI and a data folder restricted to SYSTEM + Administrators.

use std::ffi::c_void;
use std::io;
use std::path::Path;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: DPAPI returned cbData bytes at pbData, allocated with LocalAlloc.
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as *mut c_void);
        v
    }
}

/// Protects `data` for the current account (LocalSystem when running as the service).
pub fn dpapi_protect(data: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(data);
    let ent = blob(entropy);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: all pointers are valid for the duration of the call.
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            &ent,
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take(out))
}

pub fn dpapi_unprotect(data: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(data);
    let ent = blob(entropy);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as above.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            &ent,
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take(out))
}

/// SYSTEM and Administrators: full control, inherited; nobody else. "P" blocks inheritance
/// from %ProgramData% (which grants Users read access).
const DATA_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Creates the service data folder with a restrictive ACL. An existing folder is left as is
/// (the installer is responsible for fixing its ACL).
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut sa = nlm_ipc::pipe::SecurityAttributes::from_sddl(DATA_DIR_SDDL)?;
    let w: Vec<u16> = path.as_os_str().encode_wide_nul();
    // SAFETY: valid NUL-terminated path and security attributes.
    let ok = unsafe { CreateDirectoryW(w.as_ptr(), sa.as_mut_ptr()) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Owner Administrators, SYSTEM and Administrators only: for [`lock_down`].
const LOCKED_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Resets owner and DACL of the data folder and everything in it (explicit entries
/// removed). A user could have created %ProgramData%\NasLanManager before the first install
/// and kept owning it: the service would then trust a configuration, database and key file
/// that user can change (docs/security-review.zh-TW.md F12). Needs SeRestorePrivilege /
/// SeTakeOwnershipPrivilege, which LocalSystem holds.
pub fn lock_down(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::Authorization::{
        ProgressInvokeNever, TreeResetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };
    enable_privilege("SeRestorePrivilege");
    enable_privilege("SeTakeOwnershipPrivilege");
    let sd = nlm_ipc::pipe::SecurityAttributes::from_sddl(LOCKED_SDDL)?;
    let w: Vec<u16> = path.as_os_str().encode_wide_nul();
    // SAFETY: `sd` (and the owner and DACL pointers into it) outlives the call; the path is
    // NUL-terminated.
    unsafe {
        let desc = sd.descriptor();
        let mut owner: *mut c_void = std::ptr::null_mut();
        let mut defaulted = 0;
        let mut present = 0;
        let mut dacl = std::ptr::null_mut();
        if GetSecurityDescriptorOwner(desc, &mut owner, &mut defaulted) == 0
            || GetSecurityDescriptorDacl(desc, &mut present, &mut dacl, &mut defaulted) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let r = TreeResetNamedSecurityInfoW(
            w.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            owner,
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
            0,
            None,
            ProgressInvokeNever,
            std::ptr::null_mut(),
        );
        if r != 0 {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
    }
    Ok(())
}

fn is_reparse(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// Whether `dir` or anything below it is a reparse point (junction, symbolic link, mount
/// point). Reparse points are not followed. Set up by a user who created the folder before
/// the first install, one would make the service read or write elsewhere as SYSTEM
/// (docs/security-review.zh-TW.md H2). Very deep or very large trees count as suspect.
pub fn has_reparse_point(dir: &Path) -> bool {
    let mut stack = vec![(dir.to_path_buf(), 0u32)];
    let mut seen = 0u32;
    while let Some((p, depth)) = stack.pop() {
        if is_reparse(&p) {
            return true;
        }
        seen += 1;
        if seen > 100_000 || depth > 16 {
            return true;
        }
        if let Ok(rd) = std::fs::read_dir(&p) {
            for e in rd.flatten() {
                let path = e.path();
                match e.file_type() {
                    Ok(t) if t.is_dir() && !is_reparse(&path) => stack.push((path, depth + 1)),
                    _ => {
                        if is_reparse(&path) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// Moves `dir` aside ("<dir>.untrusted-<time>": renamed, nothing deleted) and creates it
/// again with the private ACL; returns where the old one went.
pub fn replace_untrusted(dir: &Path) -> io::Result<std::path::PathBuf> {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let aside = dir.with_extension(format!("untrusted-{t}"));
    std::fs::rename(dir, &aside)?;
    create_private_dir(dir)?;
    Ok(aside)
}

/// Whether the folder's owner is SYSTEM or Administrators (when [`lock_down`] failed).
pub fn trusted_owner(path: &Path) -> bool {
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION,
    };
    let w: Vec<u16> = path.as_os_str().encode_wide_nul();
    let mut owner: *mut c_void = std::ptr::null_mut();
    let mut sd: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid out pointers; the descriptor is freed after the owner was checked.
    unsafe {
        let r = GetNamedSecurityInfoW(
            w.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        );
        let ok = r == 0
            && !owner.is_null()
            && (IsWellKnownSid(owner, WinLocalSystemSid) != 0
                || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0);
        if !sd.is_null() {
            LocalFree(sd);
        }
        ok
    }
}

fn enable_privilege(name: &str) {
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let w: Vec<u16> = std::ffi::OsStr::new(name).encode_wide_nul();
    // SAFETY: plain Win32 calls; the token handle is closed.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return;
        }
        let mut tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: std::mem::zeroed(),
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        if LookupPrivilegeValueW(std::ptr::null(), w.as_ptr(), &mut tp.Privileges[0].Luid) != 0 {
            AdjustTokenPrivileges(token, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut());
        }
        windows_sys::Win32::Foundation::CloseHandle(token);
    }
}

trait EncodeWideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl EncodeWideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}
