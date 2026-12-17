//! Core of the service. `app` is platform-neutral (tested on any OS); the Windows service
//! wrapper, the named-pipe server and DPAPI live in `#[cfg(windows)]` modules.

pub mod access;
pub mod app;
pub mod dhcp;
pub mod forward;
pub mod guard;
pub mod httpc;
pub mod keyfile;
pub mod logger;
pub mod nas;
pub mod netmode;
pub mod ntp;
pub mod paths;
#[cfg(windows)]
pub mod pipe_server;
pub mod smtp;
pub mod smtpc;
pub mod snmp;
pub mod syslog;
pub mod tls;
pub mod tlsaccept;
pub mod update;
pub mod ups;
pub mod webhook;
#[cfg(windows)]
pub mod winsec;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
