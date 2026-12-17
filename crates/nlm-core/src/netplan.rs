//! What the service changes on the network for a mode, and how to undo it (M2).
//!
//! Every change is a [`Step`] recorded in a journal (`network-journal.json`) right after it
//! succeeds. Applying a mode compares the journal with the steps the mode needs: steps that
//! are no longer wanted are undone (newest first), missing ones are added in a fixed order.
//! Reverting undoes the whole journal. Only objects named `NasLanManager*` are ever created.

use crate::config::{NetworkConfig, NetworkMode};
use crate::net::{Adapter, AdapterKind, IcsRole, IcsShare, Ipv4Cidr, NetNat};
use serde::{Deserialize, Serialize};

/// Name of the firewall rule letting the service receive DHCP on the selected adapter.
pub const FIREWALL_RULE: &str = "NasLanManager-DHCP";
/// Name of the firewall rule letting the service receive e-mail (SMTP) on the adapter.
pub const FIREWALL_RULE_SMTP: &str = "NasLanManager-SMTP";
pub const FIREWALL_RULE_SYSLOG_UDP: &str = "NasLanManager-Syslog-UDP";
pub const FIREWALL_RULE_SYSLOG_TCP: &str = "NasLanManager-Syslog-TCP";
pub const FIREWALL_RULE_SNMP: &str = "NasLanManager-SNMP";
pub const FIREWALL_RULE_WEBHOOK: &str = "NasLanManager-Webhook";
/// The time server (UDP).
pub const FIREWALL_RULE_NTP: &str = "NasLanManager-NTP";

/// A receiver port that needs an inbound rule on the direct link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    pub rule: &'static str,
    pub tcp: bool,
    pub port: u16,
}

/// The receivers switched on in `cfg` (only while the link is managed).
pub fn listeners(cfg: &crate::config::AppConfig) -> Vec<Listener> {
    let mut v = Vec::new();
    if let Some(port) = cfg.smtp_port() {
        v.push(Listener {
            rule: FIREWALL_RULE_SMTP,
            tcp: true,
            port,
        });
    }
    if let Some(port) = cfg.syslog_port() {
        // TLS: TCP only.
        if !cfg.syslog.tls {
            v.push(Listener {
                rule: FIREWALL_RULE_SYSLOG_UDP,
                tcp: false,
                port,
            });
        }
        v.push(Listener {
            rule: FIREWALL_RULE_SYSLOG_TCP,
            tcp: true,
            port,
        });
    }
    if let Some(port) = cfg.snmp_port() {
        v.push(Listener {
            rule: FIREWALL_RULE_SNMP,
            tcp: false,
            port,
        });
    }
    if let Some(port) = cfg.webhook_port() {
        v.push(Listener {
            rule: FIREWALL_RULE_WEBHOOK,
            tcp: true,
            port,
        });
    }
    if let Some(port) = cfg.ntp_port() {
        v.push(Listener {
            rule: FIREWALL_RULE_NTP,
            tcp: false,
            port,
        });
    }
    v
}
/// Name of the NetNat for the WinNAT mode (must be longer than the bare product name:
/// `net::ours` refuses that, 2026-11-21).
pub const NETNAT: &str = "NasLanManager-NAT";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// ICS was turned off; these shares are turned back on when undone.
    IcsDisabled {
        shares: Vec<IcsShare>,
    },
    /// The adapter got a static address. Undo: DHCP client again (and remove the address), or
    /// the previous static addresses.
    StaticAddress {
        if_index: u32,
        cidr: Ipv4Cidr,
        was_dhcp: bool,
        previous: Vec<Ipv4Cidr>,
    },
    /// Inbound UDP 67 (DHCP) for the service on the adapter, or the TCP port given.
    FirewallRule {
        name: String,
        adapter: String,
        /// Receivers: inbound TCP or UDP on this port. Both absent (journals before M3) =
        /// the DHCP rule.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tcp_port: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        udp_port: Option<u16>,
    },
    NetNat {
        name: String,
        prefix: Ipv4Cidr,
    },
}

impl Step {
    fn kind(&self) -> u8 {
        match self {
            Step::IcsDisabled { .. } => 0,
            Step::StaticAddress { .. } => 1,
            Step::FirewallRule { .. } => 2,
            Step::NetNat { .. } => 3,
        }
    }

    /// One line for logs and the GUI.
    pub fn describe(&self, zh: bool) -> String {
        match (self, zh) {
            (Step::IcsDisabled { shares }, true) => format!(
                "停用 ICS（{}）",
                shares.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join("、")
            ),
            (Step::IcsDisabled { shares }, false) => format!(
                "ICS off ({})",
                shares.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
            ),
            (Step::StaticAddress { cidr, .. }, true) => format!("網卡設為靜態 {cidr}"),
            (Step::StaticAddress { cidr, .. }, false) => format!("static address {cidr}"),
            (
                Step::FirewallRule {
                    name,
                    adapter,
                    tcp_port,
                    udp_port,
                },
                zh,
            ) => {
                let port = match (tcp_port, udp_port) {
                    (Some(p), _) => format!("TCP {p}"),
                    (None, Some(p)) => format!("UDP {p}"),
                    (None, None) => "UDP 67".to_string(),
                };
                if zh {
                    format!("防火牆規則 {name}（{adapter}，{port}）")
                } else {
                    format!("firewall rule {name} ({adapter}, {port})")
                }
            }
            (Step::NetNat { name, prefix }, true) => format!("NetNat {name}（{prefix}）"),
            (Step::NetNat { name, prefix }, false) => format!("NetNat {name} ({prefix})"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    /// Adapter (GUID) the steps belong to.
    pub interface_id: Option<String>,
    pub steps: Vec<Step>,
}

/// What the planner needs to know about the system right now.
pub struct World<'a> {
    pub adapter: Option<&'a Adapter>,
    /// Current ICS shares (Err = unreadable: refuse to plan).
    pub ics: &'a Result<Vec<IcsShare>, String>,
    pub netnats: &'a [NetNat],
    /// Receivers switched on (each needs its own rule), see [`listeners`].
    pub listeners: Vec<Listener>,
}

/// The shares to turn off for `nas`: its PRIVATE share and the PUBLIC one. Refuses when
/// another connection also receives ICS (turning the uplink off would cut it too).
pub fn shares_to_disable(shares: &[IcsShare], nas: &Adapter) -> Result<Vec<IcsShare>, String> {
    let private = shares
        .iter()
        .find(|s| s.role == IcsRole::Private && s.guid.eq_ignore_ascii_case(&nas.guid))
        .ok_or_else(|| format!("ICS is not running on {}", nas.name))?;
    let others: Vec<&str> = shares
        .iter()
        .filter(|s| s.role == IcsRole::Private && !s.guid.eq_ignore_ascii_case(&nas.guid))
        .map(|s| s.name.as_str())
        .collect();
    if !others.is_empty() {
        return Err(format!(
            "ICS also serves {}; not touching it (turn it off by hand if that is intended)",
            others.join(", ")
        ));
    }
    let mut v = vec![private.clone()];
    v.extend(shares.iter().filter(|s| s.role == IcsRole::Public).cloned());
    Ok(v)
}

/// The adapter may be configured by us: wired, physical, not an uplink.
pub fn check_target(a: &Adapter) -> Result<(), String> {
    if !a.gateways.is_empty() {
        return Err(format!("{} has a default gateway (an uplink): refusing", a.name));
    }
    if a.virtual_adapter || a.kind != AdapterKind::Ethernet {
        return Err(format!("{} is not a physical wired adapter: refusing", a.name));
    }
    Ok(())
}

fn host(cfg: &NetworkConfig) -> Ipv4Cidr {
    Ipv4Cidr {
        addr: cfg.host_address,
        prefix: cfg.prefix_len,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Journal steps to undo, in this order (newest first).
    pub undo: Vec<Step>,
    /// Steps to perform, in this order.
    pub apply: Vec<Step>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.undo.is_empty() && self.apply.is_empty()
    }
}

/// Undo everything (mode off / ICS, uninstall).
pub fn plan_revert(journal: &Journal) -> Plan {
    Plan {
        undo: journal.steps.iter().rev().cloned().collect(),
        apply: Vec::new(),
    }
}

/// Steps to reach `cfg` from `journal`.
pub fn plan_apply(cfg: &NetworkConfig, journal: &Journal, world: &World) -> Result<Plan, String> {
    let managed = matches!(cfg.mode, NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat);
    let same_adapter = match (&journal.interface_id, &cfg.interface_id) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, _) => true,
        _ => false,
    };
    if !managed || !same_adapter {
        let mut p = plan_revert(journal);
        if managed {
            // Another adapter: undo everything first, then plan from scratch.
            let fresh = plan_apply(cfg, &Journal::default(), world)?;
            p.apply = fresh.apply;
        }
        return Ok(p);
    }

    let a = world.adapter.ok_or("the selected adapter is not present")?;
    check_target(a)?;
    let want_host = host(cfg);
    if want_host.prefix < 8 || want_host.prefix > 30 {
        return Err(format!("prefix /{} is not usable", want_host.prefix));
    }

    // Desired steps, in apply order. IcsDisabled is kept if the journal has it, added when ICS
    // currently runs on the adapter.
    let mut desired: Vec<Step> = Vec::new();
    if let Some(s) = journal.steps.iter().find(|s| matches!(s, Step::IcsDisabled { .. })) {
        desired.push(s.clone());
    } else {
        let shares = world
            .ics
            .as_ref()
            .map_err(|e| format!("ICS settings unreadable: {e}"))?;
        if shares.iter().any(|s| s.guid.eq_ignore_ascii_case(&a.guid)) {
            desired.push(Step::IcsDisabled {
                shares: shares_to_disable(shares, a)?,
            });
        }
    }
    let static_step = match journal
        .steps
        .iter()
        .find(|s| matches!(s, Step::StaticAddress { cidr, .. } if *cidr == want_host))
    {
        Some(s) => s.clone(),
        // A new host address replaces ours: what the adapter had before we touched it is
        // still what a revert must restore, not our old address.
        None if journal.steps.iter().any(|s| matches!(s, Step::StaticAddress { .. })) => {
            let Some(Step::StaticAddress { was_dhcp, previous, .. }) =
                journal.steps.iter().find(|s| matches!(s, Step::StaticAddress { .. }))
            else {
                unreachable!()
            };
            Step::StaticAddress {
                if_index: a.if_index,
                cidr: want_host,
                was_dhcp: *was_dhcp,
                previous: previous.clone(),
            }
        }
        None => {
            // The previous configuration of the adapter, as it will be once ICS is off: ICS
            // leaves a DHCP client behind (docs/research §13).
            let ics_owned = desired.iter().any(|s| matches!(s, Step::IcsDisabled { .. }))
                || journal.steps.iter().any(|s| matches!(s, Step::IcsDisabled { .. }));
            let previous: Vec<Ipv4Cidr> = if ics_owned || a.dhcp_enabled {
                Vec::new()
            } else {
                a.ipv4.iter().filter(|c| !c.addr.is_link_local()).copied().collect()
            };
            Step::StaticAddress {
                if_index: a.if_index,
                cidr: want_host,
                was_dhcp: ics_owned || a.dhcp_enabled || previous.is_empty(),
                previous,
            }
        }
    };
    desired.push(static_step);
    desired.push(Step::FirewallRule {
        name: FIREWALL_RULE.into(),
        adapter: a.name.clone(),
        tcp_port: None,
        udp_port: None,
    });
    for l in &world.listeners {
        desired.push(Step::FirewallRule {
            name: l.rule.into(),
            adapter: a.name.clone(),
            tcp_port: l.tcp.then_some(l.port),
            udp_port: (!l.tcp).then_some(l.port),
        });
    }
    if cfg.mode == NetworkMode::ManagedWithNat {
        let prefix = Ipv4Cidr {
            addr: want_host.network(),
            prefix: want_host.prefix,
        };
        let ours_present = journal
            .steps
            .iter()
            .any(|s| matches!(s, Step::NetNat { name, prefix: p } if name == NETNAT && *p == prefix));
        if !ours_present {
            // Windows supports one NAT network per host: never next to someone else's.
            let others: Vec<&NetNat> = world
                .netnats
                .iter()
                .filter(|n| !n.name.starts_with(crate::PRODUCT))
                .collect();
            if let Some(o) = others.first() {
                return Err(format!(
                    "another NetNat exists ({} {}); Windows allows only one NAT network, so WinNAT cannot be used",
                    o.name, o.internal_prefix
                ));
            }
        }
        desired.push(Step::NetNat {
            name: NETNAT.into(),
            prefix,
        });
    }

    // Diff. A step "matches" when the journal holds an identical one (FirewallRule: same name
    // and adapter; a renamed adapter re-creates the rule).
    let undo: Vec<Step> = journal
        .steps
        .iter()
        .rev()
        .filter(|s| !desired.contains(s))
        .cloned()
        .collect();
    let mut apply: Vec<Step> = desired.into_iter().filter(|s| !journal.steps.contains(s)).collect();
    apply.sort_by_key(Step::kind);
    Ok(Plan { undo, apply })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DhcpConfig;
    use std::net::Ipv4Addr;

    fn nas(ics: Option<IcsRole>, dhcp: bool, ip: &str) -> Adapter {
        Adapter {
            if_index: 22,
            guid: "{NAS}".into(),
            name: "10G".into(),
            description: "Marvell AQtion".into(),
            mac: None,
            kind: AdapterKind::Ethernet,
            up: true,
            ipv4: if ip.is_empty() {
                vec![]
            } else {
                vec![ip.parse().unwrap()]
            },
            gateways: vec![],
            dhcp_enabled: dhcp,
            dns: vec![],
            forwarding: None,
            ics,
            virtual_adapter: false,
        }
    }

    fn shares() -> Vec<IcsShare> {
        vec![
            IcsShare {
                guid: "{UP}".into(),
                name: "乙太網路".into(),
                role: IcsRole::Public,
            },
            IcsShare {
                guid: "{nas}".into(),
                name: "10G".into(),
                role: IcsRole::Private,
            },
        ]
    }

    fn cfg(mode: NetworkMode) -> NetworkConfig {
        NetworkConfig {
            mode,
            interface_id: Some("{NAS}".into()),
            host_address: Ipv4Addr::new(192, 168, 137, 1),
            prefix_len: 24,
            dhcp: DhcpConfig::default(),
            nat_dns: vec![],
        }
    }

    fn world<'a>(a: &'a Adapter, ics: &'a Result<Vec<IcsShare>, String>, nats: &'a [NetNat]) -> World<'a> {
        World {
            adapter: Some(a),
            ics,
            netnats: nats,
            listeners: vec![],
        }
    }

    fn kinds(v: &[Step]) -> Vec<u8> {
        v.iter().map(Step::kind).collect()
    }

    #[test]
    fn from_ics_to_managed_and_back() {
        // The user's PC today: ICS on the NAS adapter.
        let a = nas(Some(IcsRole::Private), false, "192.168.137.1/24");
        let ics = Ok(shares());
        let p = plan_apply(
            &cfg(NetworkMode::ManagedOnly),
            &Journal::default(),
            &world(&a, &ics, &[]),
        )
        .unwrap();
        assert!(p.undo.is_empty());
        assert_eq!(kinds(&p.apply), vec![0, 1, 2]);
        match &p.apply[1] {
            Step::StaticAddress { was_dhcp, previous, .. } => {
                assert!(*was_dhcp, "ICS leaves a DHCP client behind");
                assert!(previous.is_empty());
            }
            s => panic!("{s:?}"),
        }
        let journal = Journal {
            interface_id: Some("{NAS}".into()),
            steps: p.apply.clone(),
        };

        // Same mode again: nothing to do (ICS is off now, the journal remembers it).
        let a2 = nas(None, false, "192.168.137.1/24");
        let none = Ok(vec![]);
        let again = plan_apply(&cfg(NetworkMode::ManagedOnly), &journal, &world(&a2, &none, &[])).unwrap();
        assert!(again.is_empty(), "{again:?}");

        // Add WinNAT: only the NetNat.
        let nat = plan_apply(&cfg(NetworkMode::ManagedWithNat), &journal, &world(&a2, &none, &[])).unwrap();
        assert!(nat.undo.is_empty());
        assert_eq!(kinds(&nat.apply), vec![3]);

        // Off: everything undone, newest first; ICS last.
        let mut full = journal.clone();
        full.steps.extend(nat.apply);
        let off = plan_apply(&cfg(NetworkMode::Off), &full, &world(&a2, &none, &[])).unwrap();
        assert_eq!(kinds(&off.undo), vec![3, 2, 1, 0]);
        assert!(off.apply.is_empty());
    }

    #[test]
    fn nat_to_managed_only_removes_just_the_nat() {
        let a = nas(None, false, "192.168.137.1/24");
        let none = Ok(vec![]);
        let w = world(&a, &none, &[]);
        let first = plan_apply(&cfg(NetworkMode::ManagedWithNat), &Journal::default(), &w).unwrap();
        let j = Journal {
            interface_id: Some("{NAS}".into()),
            steps: first.apply,
        };
        let p = plan_apply(&cfg(NetworkMode::ManagedOnly), &j, &w).unwrap();
        assert_eq!(kinds(&p.undo), vec![3]);
        assert!(p.apply.is_empty());
    }

    #[test]
    fn address_change_replaces_only_the_address() {
        let a = nas(None, true, "");
        let none = Ok(vec![]);
        let w = world(&a, &none, &[]);
        let first = plan_apply(&cfg(NetworkMode::ManagedOnly), &Journal::default(), &w).unwrap();
        let j = Journal {
            interface_id: Some("{NAS}".into()),
            steps: first.apply,
        };
        let mut c = cfg(NetworkMode::ManagedOnly);
        c.host_address = Ipv4Addr::new(10, 77, 0, 1);
        let p = plan_apply(&c, &j, &w).unwrap();
        assert_eq!(kinds(&p.undo), vec![1]);
        assert_eq!(kinds(&p.apply), vec![1]);

        // As the adapter really is after the first apply: static, our address. The new step
        // must still restore the original DHCP client on revert, not our old address.
        let now = nas(None, false, "192.168.137.1/24");
        let p = plan_apply(&c, &j, &world(&now, &none, &[])).unwrap();
        match &p.apply[0] {
            Step::StaticAddress {
                cidr,
                was_dhcp,
                previous,
                ..
            } => {
                assert_eq!(cidr.addr, Ipv4Addr::new(10, 77, 0, 1));
                assert!(*was_dhcp);
                assert!(previous.is_empty());
            }
            s => panic!("{s:?}"),
        }

        // With WinNAT the NetNat follows the new subnet.
        let wn = world(&now, &none, &[]);
        let nat = plan_apply(&cfg(NetworkMode::ManagedWithNat), &j, &wn).unwrap();
        let mut jn = j.clone();
        jn.steps.extend(nat.apply);
        let mut cn = c.clone();
        cn.mode = NetworkMode::ManagedWithNat;
        let p = plan_apply(&cn, &jn, &wn).unwrap();
        assert_eq!(kinds(&p.undo), vec![3, 1]);
        assert_eq!(kinds(&p.apply), vec![1, 3]);
    }

    #[test]
    fn refusals() {
        let none = Ok(vec![]);
        // Someone else's NetNat (Docker, workspace VM…).
        let a = nas(None, false, "192.168.137.1/24");
        let nats = [NetNat {
            name: "cowork-vm-nat".into(),
            internal_prefix: "172.16.0.0/24".into(),
        }];
        let e = plan_apply(
            &cfg(NetworkMode::ManagedWithNat),
            &Journal::default(),
            &world(&a, &none, &nats),
        )
        .unwrap_err();
        assert!(e.contains("cowork-vm-nat"), "{e}");
        // Managed-only is still fine next to it.
        assert!(plan_apply(
            &cfg(NetworkMode::ManagedOnly),
            &Journal::default(),
            &world(&a, &none, &nats)
        )
        .is_ok());

        // An uplink is never touched.
        let mut up = nas(None, true, "10.40.2.127/19");
        up.gateways = vec!["10.40.31.254".parse().unwrap()];
        assert!(plan_apply(
            &cfg(NetworkMode::ManagedOnly),
            &Journal::default(),
            &world(&up, &none, &[])
        )
        .unwrap_err()
        .contains("uplink"));

        // Unreadable ICS: no guessing.
        let bad: Result<Vec<IcsShare>, String> = Err("access denied".into());
        let a = nas(None, false, "192.168.137.1/24");
        assert!(plan_apply(
            &cfg(NetworkMode::ManagedOnly),
            &Journal::default(),
            &world(&a, &bad, &[])
        )
        .unwrap_err()
        .contains("ICS"));

        // ICS also serving another connection.
        let mut three = shares();
        three.push(IcsShare {
            guid: "{X}".into(),
            name: "vEthernet (X)".into(),
            role: IcsRole::Private,
        });
        let a = nas(Some(IcsRole::Private), false, "192.168.137.1/24");
        let ics = Ok(three);
        assert!(plan_apply(
            &cfg(NetworkMode::ManagedOnly),
            &Journal::default(),
            &world(&a, &ics, &[])
        )
        .unwrap_err()
        .contains("vEthernet (X)"));
    }

    #[test]
    fn existing_static_address_is_remembered() {
        // The user had set 10.0.0.5/24 by hand: restored on revert.
        let a = nas(None, false, "10.0.0.5/24");
        let none = Ok(vec![]);
        let p = plan_apply(
            &cfg(NetworkMode::ManagedOnly),
            &Journal::default(),
            &world(&a, &none, &[]),
        )
        .unwrap();
        match &p.apply[0] {
            Step::StaticAddress { was_dhcp, previous, .. } => {
                assert!(!*was_dhcp);
                assert_eq!(previous, &vec!["10.0.0.5/24".parse().unwrap()]);
            }
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn other_adapter_reverts_first() {
        let a = nas(None, false, "192.168.137.1/24");
        let none = Ok(vec![]);
        let w = world(&a, &none, &[]);
        let old = Journal {
            interface_id: Some("{OLD}".into()),
            steps: vec![Step::FirewallRule {
                name: FIREWALL_RULE.into(),
                adapter: "USB".into(),
                tcp_port: None,
                udp_port: None,
            }],
        };
        let p = plan_apply(&cfg(NetworkMode::ManagedOnly), &old, &w).unwrap();
        assert_eq!(kinds(&p.undo), vec![2]);
        assert_eq!(kinds(&p.apply), vec![1, 2]);
    }

    fn smtp(port: u16) -> Listener {
        Listener {
            rule: FIREWALL_RULE_SMTP,
            tcp: true,
            port,
        }
    }

    #[test]
    fn listeners_follow_the_config() {
        let mut c = crate::config::AppConfig::default();
        c.smtp.enabled = true;
        c.syslog.enabled = true;
        assert!(listeners(&c).is_empty(), "link not managed");
        c.network.mode = NetworkMode::ManagedOnly;
        let l = listeners(&c);
        assert_eq!(l.len(), 3);
        assert!(l.contains(&Listener {
            rule: FIREWALL_RULE_SYSLOG_UDP,
            tcp: false,
            port: 514
        }));
        let s = Step::FirewallRule {
            name: FIREWALL_RULE_SYSLOG_UDP.into(),
            adapter: "10G".into(),
            tcp_port: None,
            udp_port: Some(514),
        };
        assert!(s.describe(true).ends_with("UDP 514）"));
    }

    /// The time server is off by default and opens UDP 123 only while the link is managed.
    #[test]
    fn ntp_rule_follows_the_switch() {
        let mut c = crate::config::AppConfig::default();
        assert!(!c.ntp.enabled);
        assert_eq!(c.ntp.port, 123);
        c.ntp.enabled = true;
        assert_eq!(c.ntp_port(), None, "link not managed");
        c.network.mode = NetworkMode::ManagedOnly;
        assert_eq!(c.ntp_port(), Some(123));
        assert_eq!(
            listeners(&c),
            vec![Listener {
                rule: FIREWALL_RULE_NTP,
                tcp: false,
                port: 123
            }]
        );
        assert!(crate::net::ours(FIREWALL_RULE_NTP).is_ok());
    }

    #[test]
    fn smtp_rule_follows_the_switch_and_port() {
        let a = nas(None, false, "192.168.137.1/24");
        let none = Ok(vec![]);
        let mut w = world(&a, &none, &[]);
        let first = plan_apply(&cfg(NetworkMode::ManagedOnly), &Journal::default(), &w).unwrap();
        let mut j = Journal {
            interface_id: Some("{NAS}".into()),
            steps: first.apply,
        };
        // Switch on: only the SMTP rule is added.
        w.listeners = vec![smtp(25)];
        let on = plan_apply(&cfg(NetworkMode::ManagedOnly), &j, &w).unwrap();
        assert!(on.undo.is_empty());
        assert_eq!(on.apply.len(), 1);
        assert!(on.apply[0].describe(true).contains("NasLanManager-SMTP（10G，TCP 25）"));
        j.steps.extend(on.apply);
        assert!(plan_apply(&cfg(NetworkMode::ManagedOnly), &j, &w).unwrap().is_empty());
        // Another port: replaced. Off: removed, the DHCP rule stays.
        w.listeners = vec![smtp(2525)];
        let p = plan_apply(&cfg(NetworkMode::ManagedOnly), &j, &w).unwrap();
        assert_eq!((p.undo.len(), p.apply.len()), (1, 1));
        w.listeners = vec![];
        let off = plan_apply(&cfg(NetworkMode::ManagedOnly), &j, &w).unwrap();
        assert!(matches!(&off.undo[..], [Step::FirewallRule { tcp_port: Some(25), .. }]));
        assert!(off.apply.is_empty());
        // Journals written before M3 (no tcp_port) still read as the DHCP rule.
        let old: Step =
            serde_json::from_str(r#"{"step":"firewall_rule","name":"NasLanManager-DHCP","adapter":"10G"}"#).unwrap();
        assert!(j.steps.contains(&old));
    }

    #[test]
    fn our_names_pass_our_own_check() {
        assert!(crate::net::ours(FIREWALL_RULE).is_ok());
        assert!(crate::net::ours(NETNAT).is_ok());
    }

    #[test]
    fn journal_round_trips() {
        let j = Journal {
            interface_id: Some("{NAS}".into()),
            steps: vec![
                Step::IcsDisabled { shares: shares() },
                Step::NetNat {
                    name: NETNAT.into(),
                    prefix: "192.168.137.0/24".parse().unwrap(),
                },
            ],
        };
        let s = serde_json::to_string_pretty(&j).unwrap();
        assert!(s.contains("\"step\": \"ics_disabled\""));
        assert_eq!(serde_json::from_str::<Journal>(&s).unwrap(), j);
    }
}
