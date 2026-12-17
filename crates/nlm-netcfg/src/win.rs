//! Read-only probing through IP Helper, the ICS COM API (HNetCfg) and WMI. Nothing here
//! changes the system.

use nlm_core::net::{
    format_mac, looks_virtual, Adapter, AdapterKind, IcsRole, IcsShare, Ipv4Cidr, Neighbor, NetNat, NetworkReport,
    PortOwner,
};
use std::net::{Ipv4Addr, UdpSocket};
use windows::core::{Interface, BSTR, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_BUFFER_OVERFLOW, ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetAdaptersAddresses, GetExtendedUdpTable, GetIpInterfaceEntry, GetIpNetTable2,
    InitializeIpInterfaceEntry, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH, MIB_IPINTERFACE_ROW, MIB_IPNET_TABLE2, MIB_UDPTABLE_OWNER_PID, UDP_TABLE_OWNER_PID,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetConnection, INetSharingConfiguration, INetSharingManager, NetSharingManager, ICSSHARINGTYPE_PRIVATE,
    ICSSHARINGTYPE_PUBLIC,
};
use windows::Win32::Networking::WinSock::{
    bind, closesocket, setsockopt, socket, WSAGetLastError, WSAStartup, AF_INET, IN_ADDR, IN_ADDR_0, IPPROTO_IP,
    IPPROTO_UDP, IP_UNICAST_IF, SOCKADDR, SOCKADDR_IN, SOCK_DGRAM, SOL_SOCKET, SO_BROADCAST, SO_EXCLUSIVEADDRUSE,
    WSADATA,
};
use windows::Win32::Networking::WinSock::{IpDadStateDeprecated, IpDadStatePreferred};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemLocator, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
};

/// RPC_C_AUTHN_WINNT / RPC_C_AUTHZ_NONE (WMI proxy security).
const AUTHN_WINNT: u32 = 10;
const AUTHZ_NONE: u32 = 0;
const IP_ADAPTER_DHCP_ENABLED: u32 = 0x4;

pub fn probe() -> NetworkReport {
    // SAFETY: COM for this thread (MTA); an existing apartment is fine too.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let ics = ics_shares();
    let adapters = adapters().map(|mut list| {
        if let Ok(shares) = &ics {
            for a in &mut list {
                a.ics = shares
                    .iter()
                    .find(|s| s.guid.eq_ignore_ascii_case(&a.guid))
                    .map(|s| s.role);
            }
        }
        list
    });
    NetworkReport {
        adapters,
        // Unknown ICS roles make every adapter "unknown" (refused), see dhcp_blockers().
        ics_error: ics.err(),
        udp67: udp_owners(67),
        netnat: netnat(),
        neighbors: neighbors(),
    }
}

fn sockaddr_v4(sa: *const SOCKADDR) -> Option<Ipv4Addr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: the pointer comes from an IP Helper structure; the family is checked first.
    unsafe {
        if (*sa).sa_family != AF_INET {
            return None;
        }
        let sin = &*(sa as *const SOCKADDR_IN);
        Some(Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes()))
    }
}

/// Adapters with addresses, gateways and forwarding (no ICS roles: cheap enough to poll).
pub fn adapters() -> Result<Vec<Adapter>, String> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut size: u32 = 32 * 1024;
    let mut buf: Vec<u64>;
    loop {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: the buffer is at least `size` bytes and 8-byte aligned.
        let r =
            unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(buf.as_mut_ptr().cast()), &mut size) };
        if r == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if r != NO_ERROR.0 {
            return Err(format!("GetAdaptersAddresses: error {r}"));
        }
        break;
    }
    let mut out = Vec::new();
    let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    // SAFETY: a linked list inside `buf`, which outlives the loop.
    unsafe {
        while !p.is_null() {
            let a = &*p;
            p = a.Next;
            let if_index = a.Anonymous1.Anonymous.IfIndex;
            let name = a.FriendlyName.to_string().unwrap_or_default();
            let description = a.Description.to_string().unwrap_or_default();
            let mut ipv4 = Vec::new();
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                // Only usable addresses: a new static address is "tentative" for a moment
                // (duplicate address detection) and binding it fails with WSAEADDRNOTAVAIL.
                let dad = (*u).DadState;
                let usable = dad == IpDadStatePreferred || dad == IpDadStateDeprecated;
                if let Some(ip) = sockaddr_v4((*u).Address.lpSockaddr).filter(|_| usable) {
                    ipv4.push(Ipv4Cidr {
                        addr: ip,
                        prefix: (*u).OnLinkPrefixLength,
                    });
                }
                u = (*u).Next;
            }
            let mut gateways = Vec::new();
            let mut g = a.FirstGatewayAddress;
            while !g.is_null() {
                gateways.extend(sockaddr_v4((*g).Address.lpSockaddr));
                g = (*g).Next;
            }
            let mut dns = Vec::new();
            let mut d = a.FirstDnsServerAddress;
            while !d.is_null() {
                dns.extend(sockaddr_v4((*d).Address.lpSockaddr));
                d = (*d).Next;
            }
            let mac_len = (a.PhysicalAddressLength as usize).min(a.PhysicalAddress.len());
            out.push(Adapter {
                if_index,
                guid: a.AdapterName.to_string().unwrap_or_default(),
                virtual_adapter: looks_virtual(&name, &description),
                name,
                description,
                mac: format_mac(&a.PhysicalAddress[..mac_len]),
                kind: AdapterKind::from_if_type(a.IfType),
                up: a.OperStatus == IfOperStatusUp,
                ipv4,
                gateways,
                dhcp_enabled: a.Anonymous2.Flags & IP_ADAPTER_DHCP_ENABLED != 0,
                dns,
                forwarding: forwarding(if_index),
                ics: None,
            });
        }
    }
    Ok(out)
}

fn forwarding(if_index: u32) -> Option<bool> {
    let mut row = MIB_IPINTERFACE_ROW::default();
    // SAFETY: valid row; the call fills it.
    unsafe {
        InitializeIpInterfaceEntry(&mut row);
        row.Family = AF_INET;
        row.InterfaceIndex = if_index;
        GetIpInterfaceEntry(&mut row).ok().ok()?;
    }
    Some(row.ForwardingEnabled)
}

/// Serializes every use of the ICS COM API in this process. The service reads ICS state on
/// the DHCP thread while a mode switch turns ICS off on another thread; the first such switch
/// on the user's PC ended the service process right after ICS was disabled (2026-11-21).
static ICS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Calls `f` for every connection ICS knows, with its sharing configuration. Any failure is
/// an error: a connection that cannot be read must not look "not shared".
fn each_connection(
    mut f: impl FnMut(&str, &str, &INetSharingConfiguration) -> Result<(), String>,
) -> Result<(), String> {
    let _guard = ICS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // SAFETY: COM calls on interfaces released on drop; VARIANTs are cleared on drop.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mgr: INetSharingManager =
            CoCreateInstance(&NetSharingManager, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        if !mgr.SharingInstalled().map_err(|e| e.to_string())?.as_bool() {
            return Ok(());
        }
        let all = mgr.EnumEveryConnection().map_err(|e| e.to_string())?;
        let en: IEnumVARIANT = all
            ._NewEnum()
            .map_err(|e| e.to_string())?
            .cast()
            .map_err(|e| e.to_string())?;
        loop {
            let mut v = [VARIANT::default()];
            let mut fetched = 0u32;
            if en.Next(&mut v, &mut fetched).is_err() || fetched == 0 {
                break;
            }
            // VT_UNKNOWN per the documentation; accept VT_DISPATCH too.
            let unk = windows::core::IUnknown::try_from(&v[0])
                .or_else(|_| windows::Win32::System::Com::IDispatch::try_from(&v[0]).and_then(|d| d.cast()))
                .map_err(|e| format!("connection: {e}"))?;
            let conn: INetConnection = unk.cast().map_err(|e| format!("connection: {e}"))?;
            let props = mgr
                .get_NetConnectionProps(&conn)
                .map_err(|e| format!("connection: {e}"))?;
            let guid = props.Guid().map_err(|e| format!("connection: {e}"))?.to_string();
            let name = props.Name().map(|n| n.to_string()).unwrap_or_default();
            let cfg = mgr
                .get_INetSharingConfigurationForINetConnection(&conn)
                .map_err(|e| format!("{name}: {e}"))?;
            f(&guid, &name, &cfg)?;
        }
    }
    Ok(())
}

/// Connections with ICS turned on, and their role.
pub fn ics_shares() -> Result<Vec<IcsShare>, String> {
    let mut out = Vec::new();
    each_connection(|guid, name, cfg| {
        // SAFETY: plain property reads.
        unsafe {
            if !cfg.SharingEnabled().map_err(|e| format!("{name}: {e}"))?.as_bool() {
                return Ok(());
            }
            let role = match cfg.SharingConnectionType().map_err(|e| format!("{name}: {e}"))? {
                t if t == ICSSHARINGTYPE_PUBLIC => IcsRole::Public,
                t if t == ICSSHARINGTYPE_PRIVATE => IcsRole::Private,
                t => return Err(format!("{name}: unknown sharing type {}", t.0)),
            };
            out.push(IcsShare {
                guid: guid.to_string(),
                name: name.to_string(),
                role,
            });
        }
        Ok(())
    })?;
    Ok(out)
}

/// EVENT_E_ALL_SUBSCRIBERS_FAILED: ICS refused the change for the moment (seen when enabling
/// the private side right after the adapter reconnected, 2026-11-21); it usually works a few
/// seconds later.
const ICS_TRANSIENT: &str = "0x80040201";

/// Turns sharing off (`on == None`) or on in the given role for one connection. Already in
/// the requested state: nothing to do. Transient refusals are retried for about 10 s.
pub fn ics_set(guid: &str, on: Option<IcsRole>) -> Result<(), String> {
    let already = ics_shares()?
        .iter()
        .find(|s| s.guid.eq_ignore_ascii_case(guid))
        .map(|s| s.role);
    if already == on {
        return Ok(());
    }
    let mut attempt = 0;
    loop {
        match ics_set_once(guid, on) {
            Err(e) if e.contains(ICS_TRANSIENT) && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            r => return r,
        }
    }
}

fn ics_set_once(guid: &str, on: Option<IcsRole>) -> Result<(), String> {
    let mut found = false;
    each_connection(|g, name, cfg| {
        if !g.eq_ignore_ascii_case(guid) {
            return Ok(());
        }
        found = true;
        // SAFETY: plain COM calls (need administrator rights).
        unsafe {
            match on {
                None => cfg.DisableSharing(),
                Some(IcsRole::Public) => cfg.EnableSharing(ICSSHARINGTYPE_PUBLIC),
                Some(IcsRole::Private) => cfg.EnableSharing(ICSSHARINGTYPE_PRIVATE),
            }
            // The error text already ends with the HRESULT, e.g. "(0x80040201)".
            .map_err(|e| format!("{name}: {e}"))
        }
    })?;
    if found {
        Ok(())
    } else {
        Err(format!("connection {guid} not found"))
    }
}

#[cfg(windows)]
fn into_udp(s: windows::Win32::Networking::WinSock::SOCKET) -> UdpSocket {
    use std::os::windows::io::FromRawSocket;
    // SAFETY: `s` is a valid socket whose ownership moves to the UdpSocket.
    unsafe { UdpSocket::from_raw_socket(s.0 as u64) }
}

/// `scripts/wincheck.sh` type-checks this file on Linux, where std has no Windows sockets.
#[cfg(not(windows))]
fn into_udp(_s: windows::Win32::Networking::WinSock::SOCKET) -> UdpSocket {
    unreachable!("type-check only")
}

/// UDP socket for the DHCP server, bound to `ip:67` of one adapter, broadcast allowed, and
/// broadcasts leaving through that adapter only (`IP_UNICAST_IF`). Returns whether the
/// binding is exclusive.
///
/// Exclusive use (`SO_EXCLUSIVEADDRUSE`) is tried first. Windows refuses it with WSAEACCES
/// (10013) while another program holds the wildcard `0.0.0.0:67` (GlassWire on the user's
/// PC, 2026-11-21); then the default binding is used, which Windows still protects against
/// takeover by other accounts (the same way ICS binds next to GlassWire).
pub fn dhcp_socket(ip: Ipv4Addr, if_index: u32) -> std::io::Result<(UdpSocket, bool)> {
    match bind_dhcp(ip, if_index, true) {
        Ok(s) => Ok((s, true)),
        Err(e) if e.raw_os_error() == Some(10013) => bind_dhcp(ip, if_index, false).map(|s| (s, false)),
        Err(e) => Err(e),
    }
}

fn bind_dhcp(ip: Ipv4Addr, if_index: u32, exclusive: bool) -> std::io::Result<UdpSocket> {
    let err = |what: &str| {
        // SAFETY: plain call.
        let code = unsafe { WSAGetLastError() }.0;
        let os = std::io::Error::from_raw_os_error(code);
        // Keep the OS code (callers match on it) and add context through the message.
        eprintln!("    {what}: {os}");
        os
    };
    // SAFETY: WinSock calls on a socket owned here until it is handed to UdpSocket (or closed
    // on failure).
    unsafe {
        let mut wsa = WSADATA::default();
        let _ = WSAStartup(0x0202, &mut wsa);
        let s = socket(AF_INET.0 as i32, SOCK_DGRAM, IPPROTO_UDP.0).map_err(std::io::Error::other)?;
        let one = 1i32.to_ne_bytes();
        // IPv4: the interface index in network byte order.
        let idx = if_index.to_be().to_ne_bytes();
        let addr = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 67u16.to_be(),
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(ip.octets()),
                },
            },
            sin_zero: [0; 8],
        };
        let r = (|| {
            if exclusive && setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, Some(&one)) != 0 {
                return Err(err("SO_EXCLUSIVEADDRUSE"));
            }
            if setsockopt(s, SOL_SOCKET, SO_BROADCAST, Some(&one)) != 0 {
                return Err(err("SO_BROADCAST"));
            }
            if setsockopt(s, IPPROTO_IP.0, IP_UNICAST_IF, Some(&idx)) != 0 {
                return Err(err("IP_UNICAST_IF"));
            }
            if bind(
                s,
                &addr as *const SOCKADDR_IN as *const SOCKADDR,
                std::mem::size_of::<SOCKADDR_IN>() as i32,
            ) != 0
            {
                return Err(err(&format!(
                    "bind {ip}:67{}",
                    if exclusive { " (exclusive)" } else { "" }
                )));
            }
            Ok(())
        })();
        match r {
            Ok(()) => Ok(into_udp(s)),
            Err(e) => {
                let _ = closesocket(s);
                Err(e)
            }
        }
    }
}

fn process_name(pid: u32) -> Option<String> {
    if pid == 0 || pid == 4 {
        return Some("System".into());
    }
    // SAFETY: the handle is closed before returning; the buffer length is passed in.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(path.rsplit('\\').next().unwrap_or(&path).to_string())
    }
}

/// Programs bound to UDP `port` (any local address).
pub fn udp_owners(port: u16) -> Result<Vec<PortOwner>, String> {
    let mut size = 0u32;
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..4 {
        // SAFETY: `buf` holds `size` bytes (or none on the first call).
        let r = unsafe {
            GetExtendedUdpTable(
                if buf.is_empty() {
                    None
                } else {
                    Some(buf.as_mut_ptr().cast())
                },
                &mut size,
                false,
                AF_INET.0 as u32,
                UDP_TABLE_OWNER_PID,
                0,
            )
        };
        if r == ERROR_INSUFFICIENT_BUFFER.0 {
            buf = vec![0u64; (size as usize).div_ceil(8) + 16];
            continue;
        }
        if r != NO_ERROR.0 {
            return Err(format!("GetExtendedUdpTable: error {r}"));
        }
        if buf.is_empty() {
            return Ok(Vec::new());
        }
        // SAFETY: the table header and `dwNumEntries` rows are inside `buf`.
        let rows = unsafe {
            let t = &*(buf.as_ptr() as *const MIB_UDPTABLE_OWNER_PID);
            std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize)
        };
        return Ok(rows
            .iter()
            .filter(|r| u16::from_be(r.dwLocalPort as u16) == port)
            .map(|r| PortOwner {
                addr: Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes()),
                port,
                pid: r.dwOwningPid,
                process: process_name(r.dwOwningPid),
            })
            .collect());
    }
    Err("GetExtendedUdpTable: the table kept growing".into())
}

/// The neighbor table of one adapter (the direct link), for the ARP watch.
pub fn neighbors_on(if_index: u32) -> Result<Vec<Neighbor>, String> {
    Ok(neighbors()?.into_iter().filter(|n| n.if_index == if_index).collect())
}

/// Asks with ARP (blocks up to about a second): the MAC of `ip` on adapter `if_index`.
pub fn resolve_neighbor(if_index: u32, ip: Ipv4Addr) -> Option<String> {
    use windows::Win32::NetworkManagement::IpHelper::{ResolveIpNetEntry2, MIB_IPNET_ROW2};
    let mut row = MIB_IPNET_ROW2 {
        InterfaceIndex: if_index,
        ..Default::default()
    };
    row.Address.si_family = AF_INET;
    row.Address.Ipv4.sin_family = AF_INET;
    row.Address.Ipv4.sin_addr = IN_ADDR {
        S_un: IN_ADDR_0 {
            S_addr: u32::from_ne_bytes(ip.octets()),
        },
    };
    // SAFETY: a valid row; Windows fills in the physical address.
    unsafe {
        if ResolveIpNetEntry2(&mut row, None) != NO_ERROR {
            return None;
        }
    }
    let len = (row.PhysicalAddressLength as usize).min(row.PhysicalAddress.len());
    format_mac(&row.PhysicalAddress[..len])
}

/// The MAC address (AA-BB-…) the neighbor table holds for `ip`, if any.
pub fn neighbor_mac(ip: Ipv4Addr) -> Option<String> {
    neighbors().ok()?.into_iter().find(|n| n.ip == ip).map(|n| n.mac)
}

fn neighbors() -> Result<Vec<Neighbor>, String> {
    let mut t: *mut MIB_IPNET_TABLE2 = std::ptr::null_mut();
    // SAFETY: Windows allocates the table; it is freed with FreeMibTable.
    unsafe {
        GetIpNetTable2(AF_INET, &mut t)
            .ok()
            .map_err(|e| format!("GetIpNetTable2: {e}"))?;
        let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
        let out = rows
            .iter()
            .filter_map(|r| {
                let ip = Ipv4Addr::from(r.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes());
                let len = (r.PhysicalAddressLength as usize).min(r.PhysicalAddress.len());
                let mac = format_mac(&r.PhysicalAddress[..len])?;
                // Skip broadcast / multicast entries.
                if ip.is_multicast() || ip.is_broadcast() || ip.octets()[3] == 255 || mac == "FF-FF-FF-FF-FF-FF" {
                    return None;
                }
                Some(Neighbor {
                    if_index: r.InterfaceIndex,
                    ip,
                    mac,
                })
            })
            .collect();
        FreeMibTable(t as *const _);
        Ok(out)
    }
}

fn wmi_string(obj: &IWbemClassObject, name: &str) -> Option<String> {
    let mut v = VARIANT::default();
    // SAFETY: `v` is a valid out VARIANT, cleared on drop.
    unsafe { obj.Get(&HSTRING::from(name), 0, &mut v, None, None).ok()? };
    BSTR::try_from(&v).ok().map(|b| b.to_string())
}

fn netnat() -> Result<Vec<NetNat>, String> {
    // SAFETY: COM calls on interfaces released on drop.
    unsafe {
        let loc: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let svc = loc
            .ConnectServer(
                &BSTR::from(r"ROOT\StandardCimv2"),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
            .map_err(|e| format!("WMI: {e}"))?;
        let _ = CoSetProxyBlanket(
            &svc,
            AUTHN_WINNT,
            AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        );
        let en: IEnumWbemClassObject = svc
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT Name, InternalIPInterfaceAddressPrefix FROM MSFT_NetNat"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .map_err(|e| format!("MSFT_NetNat: {e}"))?;
        let mut out = Vec::new();
        loop {
            let mut objs = [None];
            let mut n = 0u32;
            let hr = en.Next(WBEM_INFINITE, &mut objs, &mut n);
            if hr.is_err() || n == 0 {
                break;
            }
            if let Some(o) = &objs[0] {
                out.push(NetNat {
                    name: wmi_string(o, "Name").unwrap_or_default(),
                    internal_prefix: wmi_string(o, "InternalIPInterfaceAddressPrefix").unwrap_or_default(),
                });
            }
        }
        Ok(out)
    }
}
