//! Windows network configuration. M1 PoC: read-only probing (`probe()`); changing adapters,
//! ICS, NetNat and firewall rules follows in M2 and only for objects this software owns.

#[cfg(windows)]
mod ops;
#[cfg(windows)]
mod power_win;
/// Power actions for the UPS shutdown.
#[cfg(windows)]
pub mod power {
    pub use super::power_win::{abort, capabilities, stop};
}
#[cfg(windows)]
mod win;

pub use nlm_core::net::NetworkReport;

/// `%ProgramData%` from the known-folder API, not the environment: an elevated program
/// started from a user session inherits that user's variables, which the user can change
/// (docs/security-review.zh-TW.md L6). None where it cannot be read (and off Windows).
pub fn program_data() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
        // SAFETY: the returned string is copied, then freed with CoTaskMemFree.
        unsafe {
            let p = SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const std::ffi::c_void));
            s.map(std::path::PathBuf::from)
        }
    }
    #[cfg(not(windows))]
    None
}
#[cfg(windows)]
pub use ops::{
    firewall_allow_dhcp, firewall_allow_port, firewall_exists, firewall_remove, netnat_create, netnat_remove,
    pin_neighbor, remove_ipv4, restart_adapter, set_dhcp_ipv4, set_static_ipv4, unpin_neighbor,
};
#[cfg(windows)]
pub use win::{adapters, dhcp_socket, ics_set, ics_shares, neighbor_mac, neighbors_on, resolve_neighbor, udp_owners};

// Other platforms: same API, every call fails (keeps callers free of cfg, so their code is
// checked everywhere).
// Power actions (other platforms: none available).
#[cfg(not(windows))]
pub mod power {
    use nlm_core::ups::{PowerCapabilities, StopAction};
    pub fn capabilities() -> PowerCapabilities {
        PowerCapabilities::default()
    }
    pub fn stop(_action: StopAction, _message: &str) -> Result<(), String> {
        Err("Windows only".into())
    }
    pub fn abort() {}
}

#[cfg(not(windows))]
mod stubs {
    use nlm_core::net::Ipv4Cidr;
    use std::path::Path;
    const NA: &str = "Windows only";
    pub fn set_static_ipv4(_if_index: u32, _cidr: Ipv4Cidr) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn set_dhcp_ipv4(_if_index: u32) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn netnat_create(name: &str, _prefix: Ipv4Cidr) -> Result<(), String> {
        nlm_core::net::ours(name)?;
        Err(NA.into())
    }
    pub fn netnat_remove(name: &str) -> Result<bool, String> {
        nlm_core::net::ours(name)?;
        Err(NA.into())
    }
    pub fn firewall_allow_dhcp(name: &str, _program: &Path, _adapter: &str) -> Result<(), String> {
        nlm_core::net::ours(name)?;
        Err(NA.into())
    }
    pub fn firewall_allow_port(
        name: &str,
        _program: &Path,
        _adapter: &str,
        _tcp: bool,
        _port: u16,
    ) -> Result<(), String> {
        nlm_core::net::ours(name)?;
        Err(NA.into())
    }
    pub fn restart_adapter(_if_index: u32) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn remove_ipv4(_if_index: u32, _addr: std::net::Ipv4Addr) -> Result<(), String> {
        Err(NA.into())
    }
    pub fn firewall_exists(_name: &str) -> bool {
        false
    }
    pub fn firewall_remove(name: &str) -> Result<u32, String> {
        nlm_core::net::ours(name)?;
        Err(NA.into())
    }
}
#[cfg(not(windows))]
pub use stubs::*;

#[cfg(not(windows))]
pub fn neighbor_mac(_ip: std::net::Ipv4Addr) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn neighbors_on(_if_index: u32) -> Result<Vec<nlm_core::net::Neighbor>, String> {
    Err("Windows only".into())
}

#[cfg(not(windows))]
pub fn resolve_neighbor(_if_index: u32, _ip: std::net::Ipv4Addr) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn pin_neighbor(_if_index: u32, _ip: std::net::Ipv4Addr, _mac: &str) -> Result<(), String> {
    Err("Windows only".into())
}

#[cfg(not(windows))]
pub fn unpin_neighbor(_if_index: u32, _ip: std::net::Ipv4Addr) -> Result<(), String> {
    Err("Windows only".into())
}

#[cfg(not(windows))]
pub fn adapters() -> Result<Vec<nlm_core::net::Adapter>, String> {
    Err("Windows only".into())
}

#[cfg(not(windows))]
pub fn ics_shares() -> Result<Vec<nlm_core::net::IcsShare>, String> {
    Err("Windows only".into())
}

#[cfg(not(windows))]
pub fn ics_set(_guid: &str, _on: Option<nlm_core::net::IcsRole>) -> Result<(), String> {
    Err("Windows only".into())
}

#[cfg(not(windows))]
pub fn dhcp_socket(_ip: std::net::Ipv4Addr, _if_index: u32) -> std::io::Result<(std::net::UdpSocket, bool)> {
    Err(std::io::Error::other("Windows only"))
}

/// Reads adapters, ICS roles, IPv4 forwarding, UDP 67 owners, NetNat and neighbors.
/// Each part fails on its own. Needs no administrator rights.
#[cfg(windows)]
pub fn probe() -> NetworkReport {
    win::probe()
}

#[cfg(not(windows))]
pub fn probe() -> NetworkReport {
    fn na<T>() -> Result<T, String> {
        Err("Windows only".to_string())
    }
    NetworkReport {
        adapters: na(),
        ics_error: Some("Windows only".into()),
        udp67: na(),
        netnat: na(),
        neighbors: na(),
    }
}

#[cfg(not(windows))]
pub fn udp_owners(_port: u16) -> Result<Vec<nlm_core::net::PortOwner>, String> {
    Err("Windows only".into())
}
