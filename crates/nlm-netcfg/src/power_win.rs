//! Power actions for the UPS shutdown (ported from WinNUT-Client-RS `commands.rs`, MIT):
//! shut down, hibernate or sleep this PC, cancel a pending shutdown, and which suspend states
//! the PC supports. The service runs as LocalSystem, which holds the shutdown privilege; it is
//! enabled for the process before use.

use nlm_core::ups::{PowerCapabilities, StopAction};

fn acquire_shutdown_privilege() -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)
            .map_err(|e| format!("OpenProcessToken: {e}"))?;
        let mut luid = LUID::default();
        let r = LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid)
            .map_err(|e| format!("LookupPrivilegeValue: {e}"))
            .and_then(|_| {
                let tp = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES {
                        Luid: luid,
                        Attributes: SE_PRIVILEGE_ENABLED,
                    }],
                };
                AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None)
                    .map_err(|e| format!("AdjustTokenPrivileges: {e}"))
            });
        let _ = CloseHandle(token);
        r
    }
}

pub fn capabilities() -> PowerCapabilities {
    use windows::Win32::System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES};
    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    if !unsafe { GetPwrCapabilities(&mut caps) } {
        return PowerCapabilities::default();
    }
    PowerCapabilities {
        sleep: caps.SystemS1 || caps.SystemS2 || caps.SystemS3,
        hibernate: caps.SystemS4 && caps.HiberFilePresent,
        modern_standby: caps.AoAc,
    }
}

fn shutdown(delay_secs: u32, message: &str) -> Result<(), String> {
    use windows::core::HSTRING;
    use windows::Win32::System::Shutdown::{
        InitiateSystemShutdownExW, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_POWER, SHTDN_REASON_MINOR_ENVIRONMENT,
    };
    let msg = HSTRING::from(message);
    let reason = SHTDN_REASON_MAJOR_POWER | SHTDN_REASON_MINOR_ENVIRONMENT | SHTDN_REASON_FLAG_PLANNED;
    unsafe { InitiateSystemShutdownExW(None, &msg, delay_secs, true, false, reason) }
        .map_err(|e| format!("InitiateSystemShutdownEx: {e}"))
}

/// Runs the action now. Hibernate / sleep fall back to shutting down when the PC cannot do
/// them (a UPS about to run out must not leave the PC running).
pub fn stop(action: StopAction, message: &str) -> Result<(), String> {
    use windows::Win32::System::Power::SetSuspendState;
    if let Err(e) = acquire_shutdown_privilege() {
        eprintln!("power: {e}");
    }
    let hibernate = match action {
        StopAction::Shutdown => return shutdown(0, message),
        StopAction::Hibernate => true,
        StopAction::Sleep => false,
    };
    let caps = capabilities();
    let possible = (hibernate && caps.hibernate) || (!hibernate && caps.sleep);
    if possible && unsafe { SetSuspendState(hibernate, false, false) } {
        return Ok(());
    }
    shutdown(0, message)
}

/// Cancels a shutdown started with a delay (no effect otherwise).
pub fn abort() {
    use windows::Win32::System::Shutdown::AbortSystemShutdownW;
    let _ = acquire_shutdown_privilege();
    unsafe {
        let _ = AbortSystemShutdownW(None);
    }
}
