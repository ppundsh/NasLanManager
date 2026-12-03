//! `nlm-cli net …`: network report and the M1 proof-of-concept tools. These run locally
//! (no service). Changing commands need an elevated prompt.
//!
//!   net [--json] [--en]                 read-only report
//!   net ics-off --if <index>            turn ICS off for that adapter and its uplink (backup first)
//!   net ics-restore                     turn ICS back on from the backup
//!   net ics-enable --public <index> --private <index>   turn ICS on by hand
//!   net dhcp-poc --if <index> --reserve <mac>=<ip> [--router <ip>] [--dns <ip,ip>] [--lease <s>]
//!                                       test DHCP server on that adapter (Ctrl+C to stop)
//!   net set-static --if <index> --addr <ip/prefix>   static IPv4, DHCP client off
//!   net set-dhcp --if <index>                         back to "obtain automatically"
//!   net nat-add --name <NasLanManager…> --prefix <net/prefix>
//!   net nat-remove --name <NasLanManager…>
//!   net fw-add --name <NasLanManager…> --if <index> --program <exe>   inbound UDP 67
//!   net fw-remove --name <NasLanManager…>

use nlm_core::config::{DhcpConfig, Reservation};
use nlm_core::net::{Adapter, IcsRole, IcsShare, Ipv4Cidr, NetworkReport};
use nlm_core::netplan::{check_target, shares_to_disable};
use nlm_dhcp::pool::Pool;
use nlm_dhcp::server::ServerParams;
use std::net::Ipv4Addr;
use std::path::PathBuf;

pub fn usage() -> ! {
    eprintln!(
        "{}",
        include_str!("net.rs")
            .lines()
            .skip_while(|l| !l.starts_with("//!   net"))
            .take_while(|l| l.starts_with("//!"))
            .map(|l| l.trim_start_matches("//!"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    std::process::exit(2)
}

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].as_str())
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        None | Some("--json") | Some("--en") => {
            let report = nlm_netcfg::probe();
            if args.iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            } else {
                print!("{}", report.render(!args.iter().any(|a| a == "--en")));
            }
            Ok(())
        }
        Some("ics-off") => ics_off(arg(args, "--if").ok_or("--if <index> is required")?),
        Some("ics-restore") => ics_restore(),
        Some("ics-enable") => {
            let list = nlm_netcfg::adapters()?;
            let find = |flag: &str| -> Result<Adapter, String> {
                let idx = arg(args, flag).ok_or_else(|| format!("{flag} <index> is required"))?;
                list.iter()
                    .find(|a| a.if_index.to_string() == idx)
                    .cloned()
                    .ok_or_else(|| format!("no adapter with index {idx}"))
            };
            let (public, private) = (find("--public")?, find("--private")?);
            check_target(&private)?;
            nlm_netcfg::ics_set(&public.guid, Some(IcsRole::Public))?;
            nlm_netcfg::ics_set(&private.guid, Some(IcsRole::Private))?;
            println!("ICS on: {} (Public) -> {} (Private)", public.name, private.name);
            Ok(())
        }
        Some("dhcp-poc") => dhcp_poc(&PocArgs::parse(&args[1..])?),
        Some("set-static") => {
            let a = target_adapter(args)?;
            let cidr: Ipv4Cidr = arg(args, "--addr").ok_or("--addr <ip/prefix> is required")?.parse()?;
            nlm_netcfg::set_static_ipv4(a.if_index, cidr)?;
            println!("{}: static {cidr}, DHCP client off", a.name);
            Ok(())
        }
        Some("set-dhcp") => {
            let a = target_adapter(args)?;
            nlm_netcfg::set_dhcp_ipv4(a.if_index)?;
            println!("{}: obtains its address automatically again", a.name);
            Ok(())
        }
        Some("nat-add") => {
            let name = arg(args, "--name").ok_or("--name is required")?;
            let prefix: Ipv4Cidr = arg(args, "--prefix").ok_or("--prefix is required")?.parse()?;
            nlm_netcfg::netnat_create(name, prefix)?;
            println!("NetNat {name} {prefix} created");
            Ok(())
        }
        Some("nat-remove") => {
            let name = arg(args, "--name").ok_or("--name is required")?;
            let removed = nlm_netcfg::netnat_remove(name)?;
            println!("NetNat {name}: {}", if removed { "removed" } else { "not found" });
            Ok(())
        }
        Some("fw-add") => {
            let name = arg(args, "--name").ok_or("--name is required")?;
            let program = arg(args, "--program").ok_or("--program <exe> is required")?;
            let a = target_adapter(args)?;
            nlm_netcfg::firewall_allow_dhcp(name, std::path::Path::new(program), &a.name)?;
            println!("firewall rule {name}: inbound UDP 67 for {program} on {}", a.name);
            Ok(())
        }
        Some("fw-remove") => {
            let name = arg(args, "--name").ok_or("--name is required")?;
            println!("firewall rule {name}: {} removed", nlm_netcfg::firewall_remove(name)?);
            Ok(())
        }
        _ => usage(),
    }
}

/// The adapter of `--if`, refused when it looks like an uplink or a virtual adapter (the
/// changing commands must never hit the office network).
fn target_adapter(args: &[String]) -> Result<Adapter, String> {
    let idx = arg(args, "--if").ok_or("--if <index> is required")?;
    let list = nlm_netcfg::adapters()?;
    let a = list
        .into_iter()
        .find(|a| a.if_index.to_string() == idx)
        .ok_or_else(|| format!("no adapter with index {idx}"))?;
    check_target(&a)?;
    Ok(a)
}

fn adapter_by_index(report: &NetworkReport, idx: &str) -> Result<Adapter, String> {
    let idx: u32 = idx.parse().map_err(|_| format!("not an interface index: {idx}"))?;
    let list = report.adapters.as_ref().map_err(|e| e.clone())?;
    list.iter()
        .find(|a| a.if_index == idx)
        .cloned()
        .ok_or_else(|| format!("no adapter with index {idx} (see `nlm-cli net`)"))
}

fn backup_path() -> PathBuf {
    nlm_netcfg::program_data()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("NasLanManager")
        .join("ics-backup.json")
}

fn ics_off(idx: &str) -> Result<(), String> {
    let path = backup_path();
    if path.exists() {
        return Err(format!(
            "{} exists: ICS was already turned off by this tool. Run `nlm-cli net ics-restore` first.",
            path.display()
        ));
    }
    let report = nlm_netcfg::probe();
    let nas = adapter_by_index(&report, idx)?;
    let shares = nlm_netcfg::ics_shares()?;
    let todo = shares_to_disable(&shares, &nas)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let json = serde_json::to_string_pretty(&todo).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("backup: {}", path.display());
    for s in &todo {
        nlm_netcfg::ics_set(&s.guid, None)?;
        println!("ICS off: {} ({:?})", s.name, s.role);
    }
    println!("done. Undo with: nlm-cli net ics-restore");
    Ok(())
}

fn ics_restore() -> Result<(), String> {
    let path = backup_path();
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut shares: Vec<IcsShare> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    // The uplink first, then the receiving side.
    shares.sort_by_key(|s| s.role != IcsRole::Public);
    for s in &shares {
        nlm_netcfg::ics_set(&s.guid, Some(s.role))?;
        println!("ICS on: {} ({:?})", s.name, s.role);
    }
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("done; backup removed");
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct PocArgs {
    pub if_index: String,
    pub reserve: Reservation,
    pub routers: Vec<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub lease: u32,
}

fn ip_list(s: &str) -> Result<Vec<Ipv4Addr>, String> {
    s.split(',')
        .map(|x| x.trim().parse().map_err(|_| format!("bad address: {x}")))
        .collect()
}

impl PocArgs {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let if_index = arg(args, "--if").ok_or("--if <index> is required")?.to_string();
        let r = arg(args, "--reserve").ok_or("--reserve <mac>=<ip> is required")?;
        let (mac, ip) = r.split_once('=').ok_or("--reserve expects <mac>=<ip>")?;
        let mac = nlm_core::config::normalize_mac(mac).ok_or_else(|| format!("bad MAC: {mac}"))?;
        let ip = ip.parse().map_err(|_| format!("bad address: {ip}"))?;
        Ok(Self {
            if_index,
            reserve: Reservation {
                mac,
                ip,
                label: "PoC".into(),
            },
            routers: arg(args, "--router").map(ip_list).transpose()?.unwrap_or_default(),
            dns: arg(args, "--dns").map(ip_list).transpose()?.unwrap_or_default(),
            lease: arg(args, "--lease")
                .map(|v| v.parse().map_err(|_| format!("bad lease: {v}")))
                .transpose()?
                .unwrap_or(600),
        })
    }

    /// Pool on `host`: only the reserved MAC is served (whitelist), range .100–.199 of the
    /// subnet for completeness.
    pub fn pool(&self, host: Ipv4Cidr) -> Result<Pool, String> {
        let net = u32::from(host.network());
        let cfg = DhcpConfig {
            range_start: Ipv4Addr::from(net + 100),
            range_end: Ipv4Addr::from(net + 199),
            lease_secs: self.lease,
            whitelist_only: true,
            allowed_macs: Vec::new(),
            reservations: vec![self.reserve.clone()],
        };
        Pool::new(&cfg, host.addr, host.prefix).map_err(|e| e.to_string())
    }
}

/// One received datagram → log line and the reply to broadcast.
pub fn process(pool: &mut Pool, params: &ServerParams, data: &[u8], now: u64) -> (String, Option<Vec<u8>>) {
    let o = nlm_dhcp::server::process_datagram(pool, params, data, now);
    (o.log, o.reply)
}

fn dhcp_poc(a: &PocArgs) -> Result<(), String> {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    let report = nlm_netcfg::probe();
    let nas = adapter_by_index(&report, &a.if_index)?;
    let blockers = report.blockers(&nas);
    if !blockers.is_empty() {
        let r: Vec<&str> = blockers.iter().map(|b| b.describe(true)).collect();
        return Err(format!("{} 不能跑 DHCP：{}", nas.name, r.join("、")));
    }
    let host = *nas.ipv4.first().ok_or("no IPv4 address")?;
    let mut pool = a.pool(host)?;
    let params = ServerParams {
        routers: a.routers.clone(),
        dns: a.dns.clone(),
    };
    println!(
        "DHCP PoC on [{}] {} {host}: {} -> {}, lease {} s, router {:?}, dns {:?}. Ctrl+C to stop.",
        nas.if_index, nas.name, a.reserve.mac, a.reserve.ip, a.lease, a.routers, a.dns
    );
    let start = Instant::now();
    let stamp = || format!("[{:7.1}s]", start.elapsed().as_secs_f32());
    let target = std::net::SocketAddrV4::new(Ipv4Addr::BROADCAST, 68);
    loop {
        let sock = match nlm_netcfg::dhcp_socket(host.addr, nas.if_index) {
            Ok((s, exclusive)) => {
                println!(
                    "{} listening on {}:67 (IP_UNICAST_IF {}, {})",
                    stamp(),
                    host.addr,
                    nas.if_index,
                    if exclusive {
                        "exclusive"
                    } else {
                        "shared: another program holds 0.0.0.0:67"
                    }
                );
                s
            }
            Err(e) => {
                eprintln!("{} {e}", stamp());
                // Who holds the port (shown once per attempt).
                if let Ok(owners) = &nlm_netcfg::probe().udp67 {
                    for o in owners.iter().filter(|o| o.addr == host.addr || o.addr.is_unspecified()) {
                        eprintln!(
                            "    UDP {}:67 PID {} {}",
                            o.addr,
                            o.pid,
                            o.process.as_deref().unwrap_or("?")
                        );
                    }
                }
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        let mut buf = [0u8; 1500];
        loop {
            let (n, from) = match sock.recv_from(&mut buf) {
                Ok(v) => v,
                Err(e) => {
                    // Cable unplugged, adapter reset…: bind again.
                    eprintln!("{} receive failed: {e}; binding again", stamp());
                    std::thread::sleep(Duration::from_secs(2));
                    break;
                }
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let (line, reply) = process(&mut pool, &params, &buf[..n], now);
            println!("{} {line}  (from {from})", stamp());
            if let Some(reply) = reply {
                match sock.send_to(&reply, target) {
                    Ok(_) => println!("{}    sent to {target} via [{}]", stamp(), nas.if_index),
                    Err(e) => eprintln!("{}    send failed: {e}", stamp()),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dhcproto::v4::{DhcpOption, Flags, Message, MessageType, Opcode};
    use dhcproto::{Decodable, Decoder, Encodable, Encoder};

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    const NAS: [u8; 6] = [0x00, 0x08, 0x9b, 0x12, 0x34, 0x56];

    fn discover(mac: [u8; 6]) -> Vec<u8> {
        let mut m = Message::new_with_id(
            0x1234_5678,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            &mac,
        );
        m.set_opcode(Opcode::BootRequest);
        m.set_flags(Flags::default().set_broadcast());
        m.opts_mut().insert(DhcpOption::MessageType(MessageType::Discover));
        let mut b = Vec::new();
        m.encode(&mut Encoder::new(&mut b)).unwrap();
        b
    }

    #[test]
    fn poc_serves_only_the_nas() {
        let a = PocArgs::parse(&v(&[
            "--if",
            "22",
            "--reserve",
            "00-08-9B-12-34-56=192.168.137.92",
            "--router",
            "192.168.137.1",
            "--dns",
            "198.51.100.51,198.51.100.52",
        ]))
        .unwrap();
        assert_eq!(a.lease, 600);
        assert_eq!(a.dns.len(), 2);
        let mut pool = a.pool("192.168.137.1/24".parse().unwrap()).unwrap();
        let params = ServerParams {
            routers: a.routers.clone(),
            dns: a.dns.clone(),
        };
        let (line, reply) = process(&mut pool, &params, &discover(NAS), 1_000);
        assert!(line.contains("DISCOVER from 00:08:9b:12:34:56"), "{line}");
        assert!(line.contains("OFFER 192.168.137.92"), "{line}");
        let m = Message::decode(&mut Decoder::new(&reply.unwrap())).unwrap();
        assert_eq!(m.yiaddr(), Ipv4Addr::new(192, 168, 137, 92));

        // Any other device on the cable is ignored.
        let (line, reply) = process(&mut pool, &params, &discover([2, 0, 0, 0, 0, 1]), 1_000);
        assert!(reply.is_none());
        assert!(line.contains("ignored"), "{line}");

        let (line, reply) = process(&mut pool, &params, b"junk", 1_000);
        assert!(reply.is_none() && line.contains("not DHCP"));
    }

    #[test]
    fn poc_args() {
        assert!(PocArgs::parse(&v(&["--if", "22"])).is_err());
        assert!(PocArgs::parse(&v(&["--if", "22", "--reserve", "zz=1.2.3.4"])).is_err());
        let a = PocArgs::parse(&v(&["--if", "22", "--reserve", "00:08:9b:12:34:56=10.0.0.9"])).unwrap();
        // Outside the adapter's subnet: refused by the pool.
        assert!(a.pool("192.168.137.1/24".parse().unwrap()).is_err());
    }

    fn share(name: &str, guid: &str, role: IcsRole) -> IcsShare {
        IcsShare {
            guid: guid.into(),
            name: name.into(),
            role,
        }
    }

    #[test]
    fn ics_pair_only() {
        let nas = Adapter {
            if_index: 22,
            guid: "{AAA}".into(),
            name: "10G".into(),
            description: String::new(),
            mac: None,
            kind: nlm_core::net::AdapterKind::Ethernet,
            up: true,
            ipv4: vec![],
            gateways: vec![],
            dhcp_enabled: false,
            dns: vec![],
            forwarding: None,
            ics: None,
            virtual_adapter: false,
        };
        let pair = [
            share("乙太網路", "{BBB}", IcsRole::Public),
            share("10G", "{aaa}", IcsRole::Private),
        ];
        let todo = shares_to_disable(&pair, &nas).unwrap();
        assert_eq!(todo.len(), 2);
        assert_eq!(todo[0].role, IcsRole::Private);
        // Another receiving connection would lose its internet too: refuse.
        let mut three = pair.to_vec();
        three.push(share("vEthernet (X)", "{CCC}", IcsRole::Private));
        assert!(shares_to_disable(&three, &nas).unwrap_err().contains("vEthernet (X)"));
        // ICS not on this adapter: nothing to do.
        assert!(shares_to_disable(&pair[..1], &nas).is_err());
    }

    #[test]
    fn changing_commands_refuse_uplinks() {
        let mut a = Adapter {
            if_index: 8,
            guid: "{UP}".into(),
            name: "乙太網路".into(),
            description: String::new(),
            mac: None,
            kind: nlm_core::net::AdapterKind::Ethernet,
            up: true,
            ipv4: vec![],
            gateways: vec!["198.51.100.1".parse().unwrap()],
            dhcp_enabled: true,
            dns: vec![],
            forwarding: None,
            ics: None,
            virtual_adapter: false,
        };
        assert!(check_target(&a).unwrap_err().contains("uplink"));
        a.gateways.clear();
        assert!(check_target(&a).is_ok());
        a.virtual_adapter = true;
        assert!(check_target(&a).is_err());
    }
}
