//! Named-pipe transport (Windows only).

use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_PIPE_BUSY, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};

/// `\\.\pipe\NasLanManager`, or `\\.\pipe\NasLanManager-dev` for the console (development) mode.
pub fn pipe_name(dev: bool) -> String {
    if dev {
        format!(r"\\.\pipe\{}-dev", nlm_core::PRODUCT)
    } else {
        format!(r"\\.\pipe\{}", nlm_core::PRODUCT)
    }
}

/// SYSTEM and Administrators: full access. Interactive users: read/write (they may talk to
/// the service; privileged requests are checked per request via the client token).
/// Owner SYSTEM, explicitly: clients check it ([`server_is_local_system`]).
/// Interactive users: 0x0012019b = read + FILE_WRITE_DATA (+EA, attributes), but not
/// FILE_APPEND_DATA, which for pipes is FILE_CREATE_PIPE_INSTANCE: with GENERIC_WRITE any user
/// could add server instances of their own to the running service's pipe and receive
/// clients' requests (docs/security-review.zh-TW.md H1).
const PIPE_SDDL: &str = "O:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;IU)";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A security descriptor built from SDDL, freed on drop.
pub struct SecurityAttributes {
    sd: *mut c_void,
    sa: SECURITY_ATTRIBUTES,
}

impl SecurityAttributes {
    pub fn from_sddl(sddl: &str) -> io::Result<Self> {
        let w = wide(sddl);
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated string and out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        Ok(Self { sd, sa })
    }

    pub fn as_mut_ptr(&mut self) -> *mut SECURITY_ATTRIBUTES {
        &mut self.sa
    }

    /// The security descriptor itself.
    pub fn descriptor(&self) -> *mut c_void {
        self.sd
    }
}

impl Drop for SecurityAttributes {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.sd) };
    }
}

// The descriptor is immutable after creation.
unsafe impl Send for SecurityAttributes {}
unsafe impl Sync for SecurityAttributes {}

/// Creates one server instance. `first` sets FILE_FLAG_FIRST_PIPE_INSTANCE so another process
/// cannot pre-create (squat) the pipe name.
pub fn create_server(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let mut sa = SecurityAttributes::from_sddl(PIPE_SDDL)?;
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first).reject_remote_clients(true);
    // SAFETY: `sa` outlives the call and points at a valid SECURITY_ATTRIBUTES.
    unsafe { opts.create_with_security_attributes_raw(name, sa.as_mut_ptr() as *mut c_void) }
}

/// Connects to the service pipe, waiting while all instances are busy.
///
/// The server must be the service (LocalSystem): while the service is stopped any user can
/// create a pipe of this name, and the control center and an elevated `nlm-cli` would
/// otherwise hand it typed passwords or run an "installer" it names
/// (docs/security-review.zh-TW.md F2). The console (development) pipe is exempt.
pub async fn connect(name: &str) -> io::Result<NamedPipeClient> {
    let mut tries = 0;
    loop {
        match open_client(name) {
            Ok(c) => {
                if !name.ends_with("-dev") && !server_is_local_system(&c) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "the pipe is not served by the NasLanManager service (LocalSystem): refused",
                    ));
                }
                return Ok(c);
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && tries < 50 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Opens the client end asking for read + FILE_WRITE_DATA only: GENERIC_WRITE would include
/// FILE_APPEND_DATA (= create pipe instance), which interactive users are no longer granted
/// (see [`PIPE_SDDL`]).
fn open_client(name: &str) -> io::Result<NamedPipeClient> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, OPEN_EXISTING,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    };
    let w = wide(name);
    // SAFETY: a valid NUL-terminated name; the handle is owned by the returned client.
    unsafe {
        let h = CreateFileW(
            w.as_ptr(),
            GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            // The server may only identify us, not act as us.
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        NamedPipeClient::from_raw_handle(h as _)
    }
}

/// The process id on the other end of `server`.
pub fn client_pid(server: &NamedPipeServer) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: plain Win32 call on a handle we own.
    let ok = unsafe { GetNamedPipeClientProcessId(server.as_raw_handle() as HANDLE, &mut pid) };
    (ok != 0 && pid != 0).then_some(pid)
}

/// When process `pid` started (FILETIME ticks): with the id it names one process, even after
/// the id is reused.
pub fn process_started(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    // SAFETY: plain Win32 calls; the opened handle is closed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let z = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut e, mut k, mut u) = (z, z, z, z);
        let ok = GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u);
        CloseHandle(process);
        (ok != 0).then(|| (c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64)
    }
}

/// Whether the pipe was created by the service: its owner is LocalSystem (set explicitly in
/// [`PIPE_SDDL`]) or Administrators. A user squatting the name owns their pipe themselves and
/// cannot make either the owner. Reading the owner needs only READ_CONTROL, which the client
/// handle has (GENERIC_READ). Any failure counts as "no".
pub fn server_is_local_system(client: &NamedPipeClient) -> bool {
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::{
        IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION,
    };
    let pipe = client.as_raw_handle() as HANDLE;
    // Services run in session 0, interactive users never do.
    let mut session = u32::MAX;
    // SAFETY: plain Win32 call on a handle we own.
    let in_session_0 = unsafe {
        windows_sys::Win32::System::Pipes::GetNamedPipeServerSessionId(pipe, &mut session) != 0 && session == 0
    };
    if !in_session_0 {
        return false;
    }
    let mut owner: *mut c_void = std::ptr::null_mut();
    let mut sd: *mut c_void = std::ptr::null_mut();
    // SAFETY: the out pointers are valid; the descriptor is freed with LocalFree and the
    // owner pointer (inside it) is only used before that.
    unsafe {
        let r = GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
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

/// Whether the client's own token (not its process id, which can be reused) is elevated:
/// read by impersonating the client, which needs at least one message read first. Clients
/// connect with SECURITY_IDENTIFICATION, so the service can query but never act as them
/// (docs/security-review.zh-TW.md L7). Any failure counts as "not elevated".
pub fn client_token_elevated(pipe: HANDLE) -> bool {
    use windows_sys::Win32::Security::RevertToSelf;
    use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    // SAFETY: impersonation is reverted before returning, on the same thread, with no await
    // in between; the token handle is closed.
    unsafe {
        if ImpersonateNamedPipeClient(pipe) == 0 {
            return false;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token);
        let reverted = RevertToSelf();
        if reverted == 0 {
            // Never keep running as the client.
            std::process::abort();
        }
        if opened == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// Whether the process on the other end of `server` runs elevated (administrator token).
/// Any failure counts as "not elevated".
pub fn client_is_elevated(server: &NamedPipeServer) -> bool {
    let pipe = server.as_raw_handle() as HANDLE;
    let mut pid = 0u32;
    // SAFETY: plain Win32 calls on handles we own; every opened handle is closed.
    unsafe {
        if GetNamedPipeClientProcessId(pipe, &mut pid) == 0 {
            return false;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        CloseHandle(process);
        if opened == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}
