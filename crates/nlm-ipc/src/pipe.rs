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
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// `\\.\pipe\NasLanManager`, or `\\.\pipe\NasLanManager-dev` for the console (development) mode.
/// The development name gets a descriptor of its own (see [`create_server`]).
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
/// clients' requests.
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

/// Which security descriptor a pipe gets. Chosen from the pipe's name alone
/// ([`Descriptor::of`]), never by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Descriptor {
    /// [`PIPE_SDDL`]: the installed service's pipe, and every name that is not the
    /// development one.
    Service,
    /// The console (development) pipe.
    Development,
}

impl Descriptor {
    /// Only the exact development name selects the development descriptor: the service's
    /// name, in any spelling, and every other name get [`PIPE_SDDL`].
    fn of(name: &str) -> Self {
        if name == pipe_name(true) {
            Self::Development
        } else {
            Self::Service
        }
    }

    fn sddl(self) -> io::Result<String> {
        match self {
            Self::Service => Ok(PIPE_SDDL.to_string()),
            // No owner: a process that is not elevated cannot make SYSTEM the owner
            // (ERROR_INVALID_OWNER), so the pipe is owned by whoever runs the console
            // service. SYSTEM, Administrators and that account only: unlike the service's
            // pipe, other interactive users get nothing (they can neither connect nor add
            // instances). The account itself needs FILE_CREATE_PIPE_INSTANCE for the
            // instances the server adds, hence full access.
            Self::Development => Ok(format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{})", current_user_sid()?)),
        }
    }
}

/// The SID of the account this process runs as, as a string (`S-1-5-21-...`).
pub fn current_user_sid() -> io::Result<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{TokenUser, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // TOKEN_USER and the SID it points at (at most 68 bytes), aligned for the pointer inside.
    let mut buf = [0u64; 16];
    // SAFETY: plain Win32 calls with valid out pointers; the token handle is closed, the
    // string is freed, and the SID (inside `buf`) is only used while `buf` lives.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr() as *mut c_void,
            std::mem::size_of_val(&buf) as u32,
            &mut len,
        );
        let failed = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(failed);
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as *mut c_void);
        // It goes into an SDDL string: nothing but a plain SID may.
        let plain = sid.starts_with("S-1-") && sid.chars().all(|c| c.is_ascii_digit() || c == '-' || c == 'S');
        if !plain {
            return Err(io::Error::other("unexpected form of the user's SID"));
        }
        Ok(sid)
    }
}

/// Creates one server instance. `first` sets FILE_FLAG_FIRST_PIPE_INSTANCE so another process
/// cannot pre-create (squat) the pipe name.
///
/// The security descriptor follows from `name`: [`PIPE_SDDL`] for every name except exactly
/// `pipe_name(true)`, which gets the development descriptor (current user, SYSTEM and
/// Administrators; no SYSTEM owner, so `nlm-service --console` can create it without
/// elevation). There is no way to ask for the development descriptor under another name.
pub fn create_server(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    create(name, first, Descriptor::of(name))
}

fn create(name: &str, first: bool, descriptor: Descriptor) -> io::Result<NamedPipeServer> {
    let mut sa = SecurityAttributes::from_sddl(&descriptor.sddl()?)?;
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first).reject_remote_clients(true);
    // SAFETY: `sa` outlives the call and points at a valid SECURITY_ATTRIBUTES.
    unsafe { opts.create_with_security_attributes_raw(name, sa.as_mut_ptr() as *mut c_void) }
}

/// Connects to the service pipe, waiting while all instances are busy.
///
/// The server must be the service (LocalSystem): while the service is stopped any user can
/// create a pipe of this name, and the control center and an elevated `nlm-cli` would
/// otherwise hand it typed passwords or run an "installer" it names.
/// The console (development) pipe is exempt.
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
        (ok != 0).then_some((c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64)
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
/// connect with SECURITY_IDENTIFICATION, so the service can query but never act as them.
/// Any failure counts as "not elevated".
///
/// # Safety
/// `pipe` must be the server end of a connected named pipe that stays open for the call.
pub unsafe fn client_token_elevated(pipe: HANDLE) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// A pipe name of this test run only. It is neither the service's nor the development
    /// name, so no running service or client meets it; it ends in `-dev` because that is
    /// what makes [`connect`] skip the LocalSystem check, as for the development pipe.
    fn scratch_name() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        format!(r"\\.\pipe\nlm-ipc-test-{}-{n}-dev", std::process::id())
    }

    /// Owner and DACL of the pipe object itself, read back from the kernel as SDDL.
    fn security_of(server: &NamedPipeServer) -> String {
        let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid handle and out pointer; the descriptor is freed.
        unsafe {
            let r = GetSecurityInfo(
                server.as_raw_handle() as HANDLE,
                SE_KERNEL_OBJECT,
                what,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            );
            assert_eq!(r, 0, "GetSecurityInfo");
            let out = text_of(sd);
            LocalFree(sd);
            out
        }
    }

    /// Owner and DACL of a descriptor as SDDL.
    ///
    /// # Safety
    /// `sd` must point at a valid security descriptor.
    unsafe fn text_of(sd: *mut c_void) -> String {
        let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: valid descriptor and out pointer; the string is freed.
        unsafe {
            let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                what,
                &mut text,
                std::ptr::null_mut(),
            );
            assert_ne!(ok, 0, "descriptor to SDDL");
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text as *mut c_void);
            out
        }
    }

    /// `sddl` the way Windows writes it: some accounts get an alias instead of their SID
    /// (the built-in Administrator, RID 500, is `LA`), so expected and read-back text can
    /// only be compared in this form.
    fn canonical(sddl: &str) -> String {
        let sa = SecurityAttributes::from_sddl(sddl).unwrap();
        // SAFETY: the descriptor lives as long as `sa`.
        unsafe { text_of(sa.descriptor()) }
    }

    /// The tests here also hold when run as the built-in Administrator.
    #[test]
    fn canonical_text_uses_the_alias_of_an_account() {
        use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
        use windows_sys::Win32::Security::GetSecurityDescriptorOwner;
        let sa = SecurityAttributes::from_sddl("O:LA").unwrap();
        // SAFETY: valid descriptor and out pointers; the string is freed.
        let sid = unsafe {
            let (mut owner, mut defaulted) = (std::ptr::null_mut(), 0);
            assert_ne!(
                GetSecurityDescriptorOwner(sa.descriptor(), &mut owner, &mut defaulted),
                0
            );
            let mut text: *mut u16 = std::ptr::null_mut();
            assert_ne!(ConvertSidToStringSidW(owner, &mut text), 0);
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text as *mut c_void);
            s
        };
        assert!(sid.starts_with("S-1-5-21-") && sid.ends_with("-500"), "{sid}");
        let alias = "O:LAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;LA)";
        let plain = format!("O:{sid}D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{sid})");
        assert_ne!(plain, alias);
        assert_eq!(canonical(&plain), canonical(alias));
    }

    fn elevated() -> bool {
        let mut token: HANDLE = std::ptr::null_mut();
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        // SAFETY: plain Win32 calls; the token handle is closed.
        unsafe {
            assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token), 0);
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut elevation as *mut TOKEN_ELEVATION as *mut c_void,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            CloseHandle(token);
            assert_ne!(ok, 0);
        }
        elevation.TokenIsElevated != 0
    }

    async fn exchange_a_frame(server: NamedPipeServer, name: &str) {
        let client = connect(name).await.expect("the client connects");
        server.connect().await.expect("the server accepts");
        let (mut client, mut server) = (client, server);
        crate::write_frame(&mut client, &"ping".to_string()).await.unwrap();
        let got: Option<String> = crate::read_frame(&mut server).await.unwrap();
        assert_eq!(got.as_deref(), Some("ping"));
        crate::write_frame(&mut server, &"pong".to_string()).await.unwrap();
        let got: Option<String> = crate::read_frame(&mut client).await.unwrap();
        assert_eq!(got.as_deref(), Some("pong"));
    }

    #[test]
    fn the_service_descriptor_is_fixed() {
        assert_eq!(PIPE_SDDL, "O:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;IU)");
        assert_eq!(Descriptor::Service.sddl().unwrap(), PIPE_SDDL);
    }

    #[test]
    fn only_the_development_name_selects_the_development_descriptor() {
        assert_eq!(pipe_name(false), r"\\.\pipe\NasLanManager");
        assert_eq!(pipe_name(true), r"\\.\pipe\NasLanManager-dev");
        assert_eq!(Descriptor::of(&pipe_name(true)), Descriptor::Development);
        let service = pipe_name(false);
        let dev = pipe_name(true);
        // The service's name in any spelling (pipe names ignore case), and everything that
        // merely resembles the development name.
        let others = [
            service.clone(),
            service.to_lowercase(),
            service.to_uppercase(),
            service.replace('\\', "/"),
            format!("{service} "),
            format!("{service}\0-dev"),
            format!("{service}\\-dev"),
            format!("{service}-DEV"),
            format!("{service}-dev "),
            format!("{service}-dev-dev"),
            format!("{service}-dev\\x"),
            format!("{service}-development"),
            dev.to_lowercase(),
            dev.to_uppercase(),
            dev.trim_start_matches('\\').to_string(),
            r"\\.\pipe\-dev".to_string(),
            r"\\?\pipe\NasLanManager-dev".to_string(),
            // The same pipe to Windows (the namespace ignores case), still not the exact name.
            r"\\.\PIPE\NasLanManager-dev".to_string(),
            // Look-alikes: full-width letters and hyphen, a non-breaking hyphen, a soft hyphen.
            "\\\\.\\pipe\\\u{FF2E}asLanManager-dev".to_string(),
            "\\\\.\\pipe\\NasLanManager\u{FF0D}dev".to_string(),
            "\\\\.\\pipe\\NasLanManager\u{2011}dev".to_string(),
            "\\\\.\\pipe\\NasLanManager-\u{00AD}dev".to_string(),
            "\\\\.\\pipe\\NasLanManager-de\u{FF56}".to_string(),
            "NasLanManager-dev".to_string(),
            "-dev".to_string(),
            String::new(),
            scratch_name(),
        ];
        for name in others {
            assert_eq!(Descriptor::of(&name), Descriptor::Service, "{name:?}");
        }
    }

    #[test]
    fn the_development_descriptor_names_no_owner_and_three_accounts() {
        let sddl = Descriptor::Development.sddl().unwrap();
        let user = current_user_sid().unwrap();
        assert!(user.starts_with("S-1-"), "{user}");
        assert_eq!(sddl, format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user})"));
    }

    /// The pipe object the development descriptor produces, read back from the kernel: no
    /// SYSTEM owner is demanded (so it can be created without elevation), the DACL is
    /// protected and holds exactly SYSTEM, Administrators and the current user. Nobody else
    /// (other interactive users included) is granted anything: neither connecting nor
    /// FILE_CREATE_PIPE_INSTANCE.
    #[tokio::test]
    async fn the_development_pipe_admits_only_the_user_system_and_administrators() {
        let name = scratch_name();
        let server = create(&name, true, Descriptor::Development).expect("created without elevation");
        let user = current_user_sid().unwrap();
        let read = security_of(&server);
        let (owner, dacl) = read.split_once("D:").expect("a DACL");
        assert_eq!(
            format!("D:{dacl}"),
            canonical(&format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{user})")),
            "{read}"
        );
        // Whoever created it: the user, or Administrators when elevated. Not SYSTEM by decree.
        assert!(owner == canonical(&format!("O:{user}")) || owner == "O:BA", "{read}");
        // The server adds instances of its own (needs FILE_CREATE_PIPE_INSTANCE).
        let _second = create(&name, false, Descriptor::Development).expect("a second instance");
        exchange_a_frame(server, &name).await;
    }

    /// The service's descriptor still demands the SYSTEM owner: a process that is not
    /// elevated cannot create a pipe with it (ERROR_INVALID_OWNER), under any name but the
    /// development one.
    #[tokio::test]
    async fn the_service_descriptor_cannot_be_created_without_elevation() {
        if elevated() {
            return;
        }
        const ERROR_INVALID_OWNER: i32 = 1307;
        let name = scratch_name();
        let e = create(&name, true, Descriptor::Service).expect_err("O:SY without the privilege");
        assert_eq!(e.raw_os_error(), Some(ERROR_INVALID_OWNER), "{e}");
        let e = create_server(&name, true).expect_err("create_server picks the same descriptor");
        assert_eq!(e.raw_os_error(), Some(ERROR_INVALID_OWNER), "{e}");
    }

    /// The real development name through the public functions. Ignored by default: it holds
    /// `NasLanManager-dev` for a moment, which would collide with a development service that
    /// is running or starting. Run it alone when none is.
    #[tokio::test]
    #[ignore = "holds the development pipe name"]
    async fn the_development_name_serves_a_client_without_elevation() {
        let name = pipe_name(true);
        let server = create_server(&name, true).expect("created without elevation");
        let read = security_of(&server);
        assert!(!read.contains("IU") && !read.contains("WD"), "{read}");
        exchange_a_frame(server, &name).await;
    }
}
