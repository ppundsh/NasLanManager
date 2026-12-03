//! Changing operations (M2): static IPv4 / DHCP client, NetNat, firewall rules. Each one is a
//! single, reversible step; the service records what it did (journal) and undoes it.
//!
//! Rules (CLAUDE.md): only objects whose name starts with `NasLanManager` are created or
//! removed here; everything else is refused. No PowerShell / netsh: WMI and the firewall COM
//! API are called directly.

use nlm_core::net::Ipv4Cidr;
use std::ffi::c_void;
use std::path::Path;
use windows::core::{BSTR, HSTRING};
use windows::Win32::Foundation::VARIANT_TRUE;
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, NetFwPolicy2, NetFwRule, NET_FW_ACTION_ALLOW, NET_FW_ACTION_BLOCK,
    NET_FW_IP_PROTOCOL_TCP, NET_FW_IP_PROTOCOL_UDP, NET_FW_PROFILE2_ALL, NET_FW_RULE_DIR_IN,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_ARRAY, VT_BSTR, VT_VARIANT};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_CREATE_ONLY,
    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_FLAG_RETURN_WBEM_COMPLETE, WBEM_GENERIC_FLAG_TYPE,
    WBEM_INFINITE,
};

use nlm_core::net::ours;

const PREFIX: &str = nlm_core::PRODUCT;

fn init_com() {
    // SAFETY: COM for this thread (MTA); an existing apartment is fine too.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// VARIANT holding a SAFEARRAY of BSTR (string[] for WMI and the firewall API).
fn bstr_array(items: &[&str]) -> Result<VARIANT, String> {
    // SAFETY: the array is created here and owned by the VARIANT, which frees it on drop
    // (VariantClear); SafeArrayPutElement copies each BSTR.
    unsafe {
        let psa = SafeArrayCreateVector(VT_BSTR, 0, items.len() as u32);
        if psa.is_null() {
            return Err("SafeArrayCreateVector failed".into());
        }
        let mut v = VARIANT::default();
        {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VARENUM(VT_ARRAY.0 | VT_BSTR.0);
            inner.Anonymous.parray = psa;
        }
        for (i, s) in items.iter().enumerate() {
            let b = BSTR::from(*s);
            let idx = i as i32;
            SafeArrayPutElement(psa, &idx, b.as_ptr() as *const c_void).map_err(|e| e.to_string())?;
        }
        Ok(v)
    }
}

/// VARIANT holding a SAFEARRAY of VARIANT(BSTR): what `INetFwRule::Interfaces` expects
/// (a plain BSTR array is refused with E_INVALIDARG).
fn variant_array(items: &[&str]) -> Result<VARIANT, String> {
    // SAFETY: as in bstr_array; SafeArrayPutElement copies each VARIANT (VariantCopy).
    unsafe {
        let psa = SafeArrayCreateVector(VT_VARIANT, 0, items.len() as u32);
        if psa.is_null() {
            return Err("SafeArrayCreateVector failed".into());
        }
        let mut v = VARIANT::default();
        {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VARENUM(VT_ARRAY.0 | VT_VARIANT.0);
            inner.Anonymous.parray = psa;
        }
        for (i, s) in items.iter().enumerate() {
            let item = VARIANT::from(*s);
            let idx = i as i32;
            SafeArrayPutElement(psa, &idx, &item as *const VARIANT as *const c_void).map_err(|e| e.to_string())?;
        }
        Ok(v)
    }
}

/// Names for the WMI errors seen in practice.
fn wbem_error(e: &windows::core::Error) -> String {
    let name = match e.code().0 as u32 {
        0x8004_1002 => "WBEM_E_NOT_FOUND",
        0x8004_1003 => "WBEM_E_ACCESS_DENIED",
        0x8004_1008 => "WBEM_E_INVALID_PARAMETER",
        0x8004_1017 => "WBEM_E_INVALID_QUERY",
        0x8004_102E => "WBEM_E_INVALID_METHOD",
        0x8004_102F => "WBEM_E_INVALID_METHOD_PARAMETERS",
        0x8004_1024 => "WBEM_E_PROVIDER_NOT_CAPABLE",
        0x8004_1013 => "WBEM_E_PROVIDER_LOAD_FAILURE",
        _ => return e.to_string(),
    };
    format!("{name} (0x{:08X})", e.code().0 as u32)
}

// ---------------------------------------------------------------------------------------------
// WMI

struct Wmi {
    svc: IWbemServices,
}

impl Wmi {
    fn connect(namespace: &str) -> Result<Self, String> {
        init_com();
        // SAFETY: COM calls on interfaces released on drop.
        unsafe {
            let loc: IWbemLocator =
                CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            let svc = loc
                .ConnectServer(
                    &BSTR::from(namespace),
                    &BSTR::new(),
                    &BSTR::new(),
                    &BSTR::new(),
                    0,
                    &BSTR::new(),
                    None,
                )
                .map_err(|e| format!("WMI {namespace}: {e}"))?;
            let _ = CoSetProxyBlanket(
                &svc,
                10, // RPC_C_AUTHN_WINNT
                0,  // RPC_C_AUTHZ_NONE
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );
            Ok(Self { svc })
        }
    }

    fn query(&self, wql: &str) -> Result<Vec<IWbemClassObject>, String> {
        // SAFETY: COM calls; objects released on drop.
        unsafe {
            let en: IEnumWbemClassObject = self
                .svc
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from(wql),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
                .map_err(|e| format!("{wql}: {e}"))?;
            let mut out = Vec::new();
            loop {
                let mut objs = [None];
                let mut n = 0u32;
                if en.Next(WBEM_INFINITE, &mut objs, &mut n).is_err() || n == 0 {
                    break;
                }
                out.extend(objs[0].take());
            }
            Ok(out)
        }
    }

    fn string(obj: &IWbemClassObject, name: &str) -> Option<String> {
        let mut v = VARIANT::default();
        // SAFETY: `v` is a valid out VARIANT, cleared on drop.
        unsafe { obj.Get(&HSTRING::from(name), 0, &mut v, None, None).ok()? };
        BSTR::try_from(&v).ok().map(|b| b.to_string())
    }

    fn u32(obj: &IWbemClassObject, name: &str) -> Option<u32> {
        let mut v = VARIANT::default();
        // SAFETY: as above.
        unsafe { obj.Get(&HSTRING::from(name), 0, &mut v, None, None).ok()? };
        u32::try_from(&v).ok()
    }

    /// Calls `class.method` on the object at `path` with `args`; returns `ReturnValue`.
    fn exec(&self, path: &str, class: &str, method: &str, args: &[(&str, &VARIANT)]) -> Result<u32, String> {
        // SAFETY: COM calls; objects released on drop.
        unsafe {
            let mut cls = None;
            self.svc
                .GetObject(
                    &BSTR::from(class),
                    WBEM_FLAG_RETURN_WBEM_COMPLETE,
                    None,
                    Some(&mut cls),
                    None,
                )
                .map_err(|e| format!("{class}: {e}"))?;
            let cls = cls.ok_or_else(|| format!("{class}: not found"))?;
            let mut sig = None;
            cls.GetMethod(&HSTRING::from(method), 0, &mut sig, std::ptr::null_mut())
                .map_err(|e| format!("{class}.{method}: {e}"))?;
            let input = match sig {
                Some(s) => {
                    let inst = s.SpawnInstance(0).map_err(|e| e.to_string())?;
                    for (name, value) in args {
                        inst.Put(&HSTRING::from(*name), 0, *value, 0)
                            .map_err(|e| format!("{method}.{name}: {e}"))?;
                    }
                    Some(inst)
                }
                None => None,
            };
            let mut out = None;
            self.svc
                .ExecMethod(
                    &BSTR::from(path),
                    &BSTR::from(method),
                    WBEM_FLAG_RETURN_WBEM_COMPLETE,
                    None,
                    input.as_ref(),
                    Some(&mut out),
                    None,
                )
                .map_err(|e| format!("{class}.{method} on {path}: {}", wbem_error(&e)))?;
            Ok(out.as_ref().and_then(|o| Self::u32(o, "ReturnValue")).unwrap_or(0))
        }
    }
}

/// Path of `Win32_NetworkAdapterConfiguration` for an interface index. Its key is `Index`, a
/// different number; the relative path `Class.Index=N` is the documented form for methods.
fn adapter_config_path(wmi: &Wmi, if_index: u32) -> Result<String, String> {
    let list = wmi.query(&format!(
        "SELECT * FROM Win32_NetworkAdapterConfiguration WHERE InterfaceIndex = {if_index}"
    ))?;
    let obj = list
        .first()
        .ok_or_else(|| format!("no adapter configuration for interface {if_index}"))?;
    let index = Wmi::u32(obj, "Index").ok_or("adapter configuration without Index")?;
    Ok(format!("Win32_NetworkAdapterConfiguration.Index={index}"))
}

/// Win32_NetworkAdapterConfiguration return codes worth naming.
fn wmi_code(code: u32) -> String {
    let what = match code {
        0 => "ok",
        1 => "ok, restart required",
        64 => "method not supported on this platform",
        66 => "invalid subnet mask",
        67 => "an error occurred while processing an instance",
        70 => "invalid IP address",
        84 => "IP not enabled on adapter",
        91 => "access denied",
        _ => "error",
    };
    format!("{what} ({code})")
}

/// Gives the adapter a static IPv4 address and turns its DHCP client off (persistent; the same
/// as "Use the following IP address" in the adapter properties).
pub fn set_static_ipv4(if_index: u32, cidr: Ipv4Cidr) -> Result<(), String> {
    let wmi = Wmi::connect(r"ROOT\CIMV2")?;
    let path = adapter_config_path(&wmi, if_index)?;
    let mask = std::net::Ipv4Addr::from(if cidr.prefix == 0 {
        0
    } else {
        u32::MAX << (32 - cidr.prefix.min(32))
    });
    let ip = bstr_array(&[&cidr.addr.to_string()])?;
    let m = bstr_array(&[&mask.to_string()])?;
    match wmi.exec(
        &path,
        "Win32_NetworkAdapterConfiguration",
        "EnableStatic",
        &[("IPAddress", &ip), ("SubnetMask", &m)],
    )? {
        0 | 1 => Ok(()),
        c => Err(format!("EnableStatic {cidr}: {}", wmi_code(c))),
    }
}

/// Lets the adapter obtain its IPv4 address by DHCP again (removes the static address).
pub fn set_dhcp_ipv4(if_index: u32) -> Result<(), String> {
    let wmi = Wmi::connect(r"ROOT\CIMV2")?;
    let path = adapter_config_path(&wmi, if_index)?;
    match wmi.exec(&path, "Win32_NetworkAdapterConfiguration", "EnableDHCP", &[])? {
        0 | 1 => Ok(()),
        c => Err(format!("EnableDHCP: {}", wmi_code(c))),
    }
}

/// Disables and re-enables the adapter (like unplugging the cable for a moment), so the
/// device on the other end requests its address again right away.
pub fn restart_adapter(if_index: u32) -> Result<(), String> {
    let wmi = Wmi::connect(r"ROOT\CIMV2")?;
    let list = wmi.query(&format!(
        "SELECT * FROM Win32_NetworkAdapter WHERE InterfaceIndex = {if_index}"
    ))?;
    let obj = list
        .first()
        .ok_or_else(|| format!("no adapter with interface {if_index}"))?;
    let id = Wmi::string(obj, "DeviceID").ok_or("adapter without DeviceID")?;
    let path = format!("Win32_NetworkAdapter.DeviceID=\"{id}\"");
    match wmi.exec(&path, "Win32_NetworkAdapter", "Disable", &[])? {
        0 => {}
        c => return Err(format!("disable adapter: error {c}")),
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    match wmi.exec(&path, "Win32_NetworkAdapter", "Enable", &[])? {
        0 => Ok(()),
        c => Err(format!("enable adapter: error {c}")),
    }
}

/// Deletes one IPv4 address from the adapter (active and persistent store). Used after
/// `set_dhcp_ipv4`, which leaves the former static address in place for a while. A missing
/// address is fine.
pub fn remove_ipv4(if_index: u32, addr: std::net::Ipv4Addr) -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND};
    use windows::Win32::NetworkManagement::IpHelper::{
        DeleteUnicastIpAddressEntry, InitializeUnicastIpAddressEntry, MIB_UNICASTIPADDRESS_ROW,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, IN_ADDR, IN_ADDR_0, SOCKADDR_IN};
    let mut row = MIB_UNICASTIPADDRESS_ROW::default();
    // SAFETY: valid row initialised by Windows, then filled in.
    let r = unsafe {
        InitializeUnicastIpAddressEntry(&mut row);
        row.InterfaceIndex = if_index;
        row.Address.Ipv4 = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0,
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(addr.octets()),
                },
            },
            sin_zero: [0; 8],
        };
        DeleteUnicastIpAddressEntry(&row)
    };
    if r.is_ok() || r == ERROR_NOT_FOUND || r == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("remove {addr}: {}", windows::core::Error::from(r.to_hresult())))
    }
}

// ---------------------------------------------------------------------------------------------
// NetNat (MSFT_NetNat, ROOT\StandardCimv2)

pub fn netnat_create(name: &str, internal_prefix: Ipv4Cidr) -> Result<(), String> {
    ours(name)?;
    let wmi = Wmi::connect(r"ROOT\StandardCimv2")?;
    // SAFETY: COM calls; objects released on drop.
    unsafe {
        let mut cls = None;
        wmi.svc
            .GetObject(
                &BSTR::from("MSFT_NetNat"),
                WBEM_FLAG_RETURN_WBEM_COMPLETE,
                None,
                Some(&mut cls),
                None,
            )
            .map_err(|e| format!("MSFT_NetNat: {e}"))?;
        let cls = cls.ok_or("MSFT_NetNat: not found")?;
        let inst = cls.SpawnInstance(0).map_err(|e| e.to_string())?;
        let net = Ipv4Cidr {
            addr: internal_prefix.network(),
            prefix: internal_prefix.prefix,
        };
        for (k, v) in [
            ("Name", name.to_string()),
            ("InternalIPInterfaceAddressPrefix", net.to_string()),
        ] {
            inst.Put(&HSTRING::from(k), 0, &VARIANT::from(v.as_str()), 0)
                .map_err(|e| format!("MSFT_NetNat.{k}: {e}"))?;
        }
        wmi.svc
            .PutInstance(&inst, WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_CREATE_ONLY.0), None, None)
            .map_err(|e| format!("New NetNat {name} {net}: {e}"))?;
    }
    Ok(())
}

/// Removes our NetNat `name`. Ok(false) when it does not exist.
pub fn netnat_remove(name: &str) -> Result<bool, String> {
    ours(name)?;
    let wmi = Wmi::connect(r"ROOT\StandardCimv2")?;
    let quoted = name.replace('\'', "");
    let list = wmi.query(&format!("SELECT * FROM MSFT_NetNat WHERE Name = '{quoted}'"))?;
    let mut removed = false;
    for obj in list {
        let path = Wmi::string(&obj, "__PATH").ok_or("NetNat without path")?;
        // SAFETY: plain COM call.
        unsafe {
            wmi.svc
                .DeleteInstance(&BSTR::from(path), WBEM_FLAG_RETURN_WBEM_COMPLETE, None, None)
                .map_err(|e| format!("Remove NetNat {name}: {e}"))?;
        }
        removed = true;
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------------------------
// Windows Firewall (INetFwPolicy2)

fn policy() -> Result<INetFwPolicy2, String> {
    init_com();
    // SAFETY: plain COM creation.
    unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).map_err(|e| format!("firewall: {e}")) }
}

/// Inbound UDP 67 for `program` on one adapter (by its Windows name), all profiles.
pub fn firewall_allow_dhcp(name: &str, program: &Path, adapter_name: &str) -> Result<(), String> {
    firewall_allow(
        name,
        program,
        adapter_name,
        NET_FW_IP_PROTOCOL_UDP.0,
        67,
        "DHCP server for the direct NAS link (NasLanManager)",
    )
}

/// Inbound TCP or UDP `port` for `program` on one adapter (the receivers).
pub fn firewall_allow_port(name: &str, program: &Path, adapter_name: &str, tcp: bool, port: u16) -> Result<(), String> {
    firewall_allow(
        name,
        program,
        adapter_name,
        if tcp {
            NET_FW_IP_PROTOCOL_TCP.0
        } else {
            NET_FW_IP_PROTOCOL_UDP.0
        },
        port,
        "Receiver for NAS notifications on the direct link (NasLanManager)",
    )
}

fn firewall_allow(
    name: &str,
    program: &Path,
    adapter_name: &str,
    protocol: i32,
    port: u16,
    description: &str,
) -> Result<(), String> {
    ours(name)?;
    firewall_remove(name)?;
    add_rule(name, program, &[adapter_name], protocol, port, description, true)?;
    // The same port blocked on every other adapter. Block rules beat any allow rule, so a
    // datagram claiming to come from the NAS but arriving through another network (spoofed,
    // e.g. routed in through the uplink) never reaches the service, whatever else the
    // firewall allows (docs/security-review.zh-TW.md F4). Adapters added later are covered
    // at the next apply.
    let others: Vec<String> = crate::win::adapters()
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.name)
        .filter(|n| !n.is_empty() && n != adapter_name)
        .collect();
    if !others.is_empty() {
        let names: Vec<&str> = others.iter().map(String::as_str).collect();
        add_rule(
            &format!("{name}{OTHERS}"),
            program,
            &names,
            protocol,
            port,
            "Blocks this NasLanManager port on every adapter except the direct link",
            false,
        )?;
    }
    Ok(())
}

/// Suffix of the block rule that goes with an allow rule.
const OTHERS: &str = "-OtherAdapters";

fn add_rule(
    name: &str,
    program: &Path,
    adapters: &[&str],
    protocol: i32,
    port: u16,
    description: &str,
    allow: bool,
) -> Result<(), String> {
    let p = policy()?;
    // SAFETY: COM calls; objects released on drop.
    unsafe {
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let set = |r: windows::core::Result<()>, what: &str| r.map_err(|e| format!("firewall rule {what}: {e}"));
        set(rule.SetName(&BSTR::from(name)), "name")?;
        set(rule.SetDescription(&BSTR::from(description)), "description")?;
        set(rule.SetGrouping(&BSTR::from(PREFIX)), "group")?;
        set(
            rule.SetApplicationName(&BSTR::from(program.to_string_lossy().as_ref())),
            "program",
        )?;
        set(rule.SetProtocol(protocol), "protocol")?;
        set(rule.SetLocalPorts(&BSTR::from(port.to_string())), "port")?;
        set(rule.SetDirection(NET_FW_RULE_DIR_IN), "direction")?;
        set(rule.SetInterfaces(&variant_array(adapters)?), "interface")?;
        set(rule.SetProfiles(NET_FW_PROFILE2_ALL.0), "profiles")?;
        set(
            rule.SetAction(if allow {
                NET_FW_ACTION_ALLOW
            } else {
                NET_FW_ACTION_BLOCK
            }),
            "action",
        )?;
        set(rule.SetEnabled(VARIANT_TRUE), "enabled")?;
        let rules = p.Rules().map_err(|e| e.to_string())?;
        rules.Add(&rule).map_err(|e| format!("add firewall rule {name}: {e}"))?;
    }
    Ok(())
}

pub fn firewall_exists(name: &str) -> bool {
    let Ok(p) = policy() else { return false };
    // SAFETY: COM calls.
    unsafe { p.Rules().and_then(|r| r.Item(&BSTR::from(name))).is_ok() }
}

// ---------------------------------------------------------------------------------------------
// Pinned neighbors (ARP pinning, opt-in): a permanent entry makes this PC ignore ARP replies
// that claim a fixed device's address. Only entries the service recorded as its own are
// removed (they carry no name; the service keeps the list).

fn neighbor_row(if_index: u32, ip: std::net::Ipv4Addr) -> windows::Win32::NetworkManagement::IpHelper::MIB_IPNET_ROW2 {
    use windows::Win32::Networking::WinSock::{AF_INET, IN_ADDR, IN_ADDR_0};
    let mut row = windows::Win32::NetworkManagement::IpHelper::MIB_IPNET_ROW2 {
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
    row
}

/// A permanent neighbor entry `ip` → `mac` ("AA-BB-…" or "aa:bb:…") on adapter `if_index`.
pub fn pin_neighbor(if_index: u32, ip: std::net::Ipv4Addr, mac: &str) -> Result<(), String> {
    use windows::Win32::NetworkManagement::IpHelper::{CreateIpNetEntry2, DeleteIpNetEntry2};
    use windows::Win32::Networking::WinSock::NlnsPermanent;
    let bytes: Vec<u8> = mac
        .split(['-', ':'])
        .filter_map(|h| u8::from_str_radix(h, 16).ok())
        .collect();
    if bytes.len() != 6 {
        return Err(format!("{mac}: not a MAC address"));
    }
    let mut row = neighbor_row(if_index, ip);
    row.PhysicalAddress[..6].copy_from_slice(&bytes);
    row.PhysicalAddressLength = 6;
    row.State = NlnsPermanent;
    // SAFETY: valid rows; an existing (dynamic) entry is replaced.
    unsafe {
        let _ = DeleteIpNetEntry2(&neighbor_row(if_index, ip));
        let r = CreateIpNetEntry2(&row);
        if r.0 != 0 {
            return Err(format!("CreateIpNetEntry2 {ip}: error {}", r.0));
        }
    }
    Ok(())
}

/// Removes the neighbor entry for `ip` on adapter `if_index` (it is learnt again by ARP).
pub fn unpin_neighbor(if_index: u32, ip: std::net::Ipv4Addr) -> Result<(), String> {
    use windows::Win32::NetworkManagement::IpHelper::DeleteIpNetEntry2;
    // SAFETY: a valid row.
    let r = unsafe { DeleteIpNetEntry2(&neighbor_row(if_index, ip)) };
    match r.0 {
        0 | 1168 => Ok(()), // ERROR_NOT_FOUND: already gone
        e => Err(format!("DeleteIpNetEntry2 {ip}: error {e}")),
    }
}

/// Removes every rule named `name` (and its block rule for the other adapters); returns how
/// many.
pub fn firewall_remove(name: &str) -> Result<u32, String> {
    ours(name)?;
    let p = policy()?;
    let mut n = 0;
    // SAFETY: COM calls.
    unsafe {
        let rules = p.Rules().map_err(|e| e.to_string())?;
        for nm in [name.to_string(), format!("{name}{OTHERS}")] {
            let b = BSTR::from(nm.as_str());
            // Remove() deletes one rule per call.
            let mut k = 0;
            while rules.Item(&b).is_ok() && k < 64 {
                rules
                    .Remove(&b)
                    .map_err(|e| format!("remove firewall rule {nm}: {e}"))?;
                k += 1;
            }
            n += k;
        }
    }
    Ok(n)
}
