//! Carries out network plans (`nlm_core::netplan`) and keeps the journal.
//!
//! Write-ahead: each step is written to `network-journal.json` *before* it is carried out, so
//! a crash, a power cut or a service stop in the middle of a step never loses track of it (a
//! stop during "ICS off" once left ICS disabled but unrecorded, 2026-11-21). Undoing is
//! idempotent, so undoing a step that never fully happened is harmless. If a step fails, it
//! and the steps done in the same run are undone again (newest first).

use log::{info, warn};
use nlm_core::config::NetworkConfig;
use nlm_core::net::{IcsRole, IcsShare, NetworkReport};
use nlm_core::netplan::{plan_apply, plan_revert, Journal, Plan, Step, World};
use std::path::{Path, PathBuf};

/// The system operations a step needs (real: `nlm-netcfg`; tests: a fake).
pub trait NetChanger {
    fn report(&self) -> NetworkReport;
    fn ics_shares(&self) -> Result<Vec<IcsShare>, String>;
    fn ics_set(&self, guid: &str, on: Option<IcsRole>) -> Result<(), String>;
    fn set_static(&self, if_index: u32, cidr: nlm_core::net::Ipv4Cidr) -> Result<(), String>;
    fn set_dhcp(&self, if_index: u32) -> Result<(), String>;
    fn remove_ipv4(&self, if_index: u32, addr: std::net::Ipv4Addr) -> Result<(), String>;
    /// A receiver rule on that TCP / UDP port; both None = the DHCP rule (UDP 67).
    fn firewall_add(
        &self,
        name: &str,
        adapter: &str,
        tcp_port: Option<u16>,
        udp_port: Option<u16>,
    ) -> Result<(), String>;
    fn firewall_remove(&self, name: &str) -> Result<(), String>;
    fn nat_add(&self, name: &str, prefix: nlm_core::net::Ipv4Cidr) -> Result<(), String>;
    fn nat_remove(&self, name: &str) -> Result<(), String>;
    /// Link down and up, so the NAS asks for its address again at once.
    fn restart_adapter(&self, if_index: u32) -> Result<(), String>;
    /// Whether the adapter is connected again (cheap; polled after a restart).
    fn link_up(&self, if_index: u32) -> bool;
    fn sleep(&self, d: std::time::Duration) {
        std::thread::sleep(d);
    }
}

/// How long `network apply` waits for the link after restarting the adapter (10 GbE links
/// took over 25 s to come back on the user's PC, 2026-11-21).
const LINK_WAIT_SECS: u64 = 60;

/// The real system; the firewall rule names this service executable.
pub struct SystemChanger {
    pub program: PathBuf,
}

impl NetChanger for SystemChanger {
    fn report(&self) -> NetworkReport {
        nlm_netcfg::probe()
    }
    fn ics_shares(&self) -> Result<Vec<IcsShare>, String> {
        nlm_netcfg::ics_shares()
    }
    fn ics_set(&self, guid: &str, on: Option<IcsRole>) -> Result<(), String> {
        nlm_netcfg::ics_set(guid, on)
    }
    fn set_static(&self, if_index: u32, cidr: nlm_core::net::Ipv4Cidr) -> Result<(), String> {
        nlm_netcfg::set_static_ipv4(if_index, cidr)
    }
    fn set_dhcp(&self, if_index: u32) -> Result<(), String> {
        nlm_netcfg::set_dhcp_ipv4(if_index)
    }
    fn remove_ipv4(&self, if_index: u32, addr: std::net::Ipv4Addr) -> Result<(), String> {
        nlm_netcfg::remove_ipv4(if_index, addr)
    }
    fn firewall_add(
        &self,
        name: &str,
        adapter: &str,
        tcp_port: Option<u16>,
        udp_port: Option<u16>,
    ) -> Result<(), String> {
        match (tcp_port, udp_port) {
            (Some(p), _) => nlm_netcfg::firewall_allow_port(name, &self.program, adapter, true, p),
            (None, Some(p)) => nlm_netcfg::firewall_allow_port(name, &self.program, adapter, false, p),
            (None, None) => nlm_netcfg::firewall_allow_dhcp(name, &self.program, adapter),
        }
    }
    fn firewall_remove(&self, name: &str) -> Result<(), String> {
        nlm_netcfg::firewall_remove(name).map(|_| ())
    }
    fn nat_add(&self, name: &str, prefix: nlm_core::net::Ipv4Cidr) -> Result<(), String> {
        nlm_netcfg::netnat_create(name, prefix)
    }
    fn nat_remove(&self, name: &str) -> Result<(), String> {
        nlm_netcfg::netnat_remove(name).map(|_| ())
    }
    fn restart_adapter(&self, if_index: u32) -> Result<(), String> {
        nlm_netcfg::restart_adapter(if_index)
    }
    fn link_up(&self, if_index: u32) -> bool {
        nlm_netcfg::adapters()
            .map(|l| l.iter().any(|a| a.if_index == if_index && a.up && !a.ipv4.is_empty()))
            .unwrap_or(false)
    }
}

/// The adapter whose addressing a plan changes (ICS or static address steps), if any. Only
/// these changes need the NAS to ask for an address again; firewall and NetNat do not (the
/// NAT mode's router option arrives with the next renewal).
fn affected_adapter(plan: &Plan, journal: &Journal) -> Option<u32> {
    let addressing = plan
        .undo
        .iter()
        .chain(plan.apply.iter())
        .any(|s| matches!(s, Step::IcsDisabled { .. } | Step::StaticAddress { .. }));
    if !addressing {
        return None;
    }
    plan.undo
        .iter()
        .chain(plan.apply.iter())
        .chain(journal.steps.iter())
        .find_map(|s| match s {
            Step::StaticAddress { if_index, .. } => Some(*if_index),
            _ => None,
        })
}

fn perform(ch: &dyn NetChanger, s: &Step) -> Result<(), String> {
    match s {
        Step::IcsDisabled { shares } => {
            for sh in shares {
                ch.ics_set(&sh.guid, None)?;
            }
            Ok(())
        }
        Step::StaticAddress { if_index, cidr, .. } => ch.set_static(*if_index, *cidr),
        Step::FirewallRule {
            name,
            adapter,
            tcp_port,
            udp_port,
        } => ch.firewall_add(name, adapter, *tcp_port, *udp_port),
        Step::NetNat { name, prefix } => ch.nat_add(name, *prefix),
    }
}

fn undo(ch: &dyn NetChanger, s: &Step) -> Result<(), String> {
    match s {
        Step::IcsDisabled { shares } => {
            // The uplink first, then the receiving side (as ics-restore does). Shares that are
            // already on in that role are left alone (idempotent undo).
            let now = ch.ics_shares().unwrap_or_default();
            let mut v = shares.clone();
            v.sort_by_key(|s| s.role != IcsRole::Public);
            for sh in &v {
                if now
                    .iter()
                    .any(|n| n.guid.eq_ignore_ascii_case(&sh.guid) && n.role == sh.role)
                {
                    continue;
                }
                ch.ics_set(&sh.guid, Some(sh.role))?;
            }
            Ok(())
        }
        Step::StaticAddress {
            if_index,
            cidr,
            was_dhcp,
            previous,
        } => {
            if *was_dhcp || previous.is_empty() {
                ch.set_dhcp(*if_index)?;
                // EnableDHCP leaves the static address in place for a while.
                ch.remove_ipv4(*if_index, cidr.addr)
            } else {
                ch.set_static(*if_index, previous[0])
            }
        }
        Step::FirewallRule { name, .. } => ch.firewall_remove(name),
        Step::NetNat { name, .. } => ch.nat_remove(name),
    }
}

pub struct NetMode {
    journal_path: PathBuf,
}

impl NetMode {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            journal_path: data_dir.join("network-journal.json"),
        }
    }

    pub fn journal(&self) -> Journal {
        std::fs::read(&self.journal_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, j: &Journal) -> Result<(), String> {
        let b = serde_json::to_vec_pretty(j).map_err(|e| e.to_string())?;
        // Write-then-rename: never a half-written journal.
        let tmp = self.journal_path.with_extension("json.tmp");
        std::fs::write(&tmp, b).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.journal_path).map_err(|e| format!("{}: {e}", self.journal_path.display()))
    }

    /// Brings the network to `cfg`. Returns the steps done (undone ones prefixed with "-").
    /// `listeners`: receivers switched on (their firewall rules are part of the plan).
    pub fn apply(
        &self,
        cfg: &NetworkConfig,
        listeners: Vec<nlm_core::netplan::Listener>,
        ch: &dyn NetChanger,
    ) -> Result<Vec<String>, String> {
        let journal = self.journal();
        let report = ch.report();
        let adapter = cfg.interface_id.as_ref().and_then(|id| {
            report
                .adapters
                .as_ref()
                .ok()
                .and_then(|l| l.iter().find(|a| a.guid.eq_ignore_ascii_case(id)))
        });
        let ics = ch.ics_shares();
        let nats = report.netnat.clone().unwrap_or_default();
        let plan = plan_apply(
            cfg,
            &journal,
            &World {
                adapter,
                ics: &ics,
                netnats: &nats,
                listeners,
            },
        )?;
        self.execute(plan, journal, cfg.interface_id.clone(), ch)
    }

    /// Recreates the firewall rules the journal says are in place (allow on the direct link,
    /// block on every other adapter). At start-up: an update brings new block rules, and
    /// adapters may have been added since (docs/security-review.zh-TW.md F4).
    pub fn refresh_firewall(&self, ch: &dyn NetChanger) -> Vec<String> {
        let mut errors = Vec::new();
        for s in self.journal().steps {
            if let Step::FirewallRule {
                name,
                adapter,
                tcp_port,
                udp_port,
            } = s
            {
                if let Err(e) = ch.firewall_add(&name, &adapter, tcp_port, udp_port) {
                    errors.push(format!("{name}: {e}"));
                }
            }
        }
        errors
    }

    /// Undoes everything in the journal (mode off, uninstall).
    pub fn revert(&self, ch: &dyn NetChanger) -> Result<Vec<String>, String> {
        let journal = self.journal();
        self.execute(plan_revert(&journal), journal, None, ch)
    }

    fn execute(
        &self,
        plan: Plan,
        mut journal: Journal,
        interface_id: Option<String>,
        ch: &dyn NetChanger,
    ) -> Result<Vec<String>, String> {
        let bounce = affected_adapter(&plan, &journal);
        let mut done = self.execute_steps(&plan, &mut journal, interface_id, ch)?;
        if let Some(idx) = bounce {
            match ch.restart_adapter(idx) {
                Ok(()) => {
                    // Return only once the link is back, so the caller (and the DHCP server,
                    // nudged right after) sees the final state.
                    let mut waited = 0;
                    while !ch.link_up(idx) && waited < LINK_WAIT_SECS {
                        ch.sleep(std::time::Duration::from_secs(1));
                        waited += 1;
                    }
                    if ch.link_up(idx) {
                        done.push(format!("↻ 網卡重新連線（{waited} 秒），NAS 會立即重新取得位址"));
                    } else {
                        done.push(format!(
                            "↻ 網卡已重新啟用，但 {LINK_WAIT_SECS} 秒內未連線：請確認網路線"
                        ));
                    }
                }
                // Not fatal: the NAS picks the change up at its next renewal or reconnect.
                Err(e) => {
                    warn!("network: restarting adapter {idx}: {e}");
                    done.push(format!("! 網卡未能重新連線（{e}）：請拔插 NAS 網路線一次"));
                }
            }
        }
        Ok(done)
    }

    fn execute_steps(
        &self,
        plan: &Plan,
        journal: &mut Journal,
        interface_id: Option<String>,
        ch: &dyn NetChanger,
    ) -> Result<Vec<String>, String> {
        let mut done = Vec::new();
        for s in &plan.undo {
            undo(ch, s).map_err(|e| format!("undo {}: {e}", s.describe(false)))?;
            journal.steps.retain(|x| x != s);
            if journal.steps.is_empty() {
                journal.interface_id = None;
            }
            self.save(journal)?;
            info!("network: undone {}", s.describe(false));
            done.push(format!("- {}", s.describe(true)));
        }
        let mut applied: Vec<&Step> = Vec::new();
        for s in &plan.apply {
            // Recorded first (write-ahead), see the module docs.
            journal.interface_id = interface_id.clone();
            journal.steps.push(s.clone());
            self.save(journal)?;
            if let Err(e) = perform(ch, s) {
                warn!("network: {} failed: {e}; rolling back", s.describe(false));
                // The failed step may be half done (e.g. one of two ICS connections).
                match undo(ch, s) {
                    Ok(()) => journal.steps.retain(|x| x != s),
                    Err(e2) => warn!("network: undoing the failed {} failed: {e2}", s.describe(false)),
                }
                let mut rollback = Vec::new();
                for d in applied.iter().rev() {
                    match undo(ch, d) {
                        Ok(()) => {
                            journal.steps.retain(|x| x != *d);
                            rollback.push(d.describe(true));
                        }
                        Err(e2) => warn!("network: rollback of {} failed: {e2}", d.describe(false)),
                    }
                }
                if journal.steps.is_empty() {
                    journal.interface_id = None;
                }
                self.save(journal)?;
                let mut msg = format!("{}: {e}", s.describe(true));
                if !rollback.is_empty() {
                    msg.push_str(&format!("（已復原：{}）", rollback.join("、")));
                }
                return Err(msg);
            }
            info!("network: done {}", s.describe(false));
            applied.push(s);
            done.push(format!("+ {}", s.describe(true)));
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::config::{DhcpConfig, NetworkMode};
    use nlm_core::net::{Adapter, AdapterKind, Ipv4Cidr};
    use std::cell::RefCell;
    use std::net::Ipv4Addr;

    #[derive(Default)]
    struct Fake {
        log: RefCell<Vec<String>>,
        ics_on: RefCell<bool>,
        fail_on: Option<&'static str>,
    }

    impl Fake {
        fn act(&self, what: String) -> Result<(), String> {
            if self.fail_on.is_some_and(|f| what.starts_with(f)) {
                return Err(format!("{what} refused"));
            }
            self.log.borrow_mut().push(what);
            Ok(())
        }
    }

    fn adapter(ics: bool) -> Adapter {
        Adapter {
            if_index: 22,
            guid: "{NAS}".into(),
            name: "10G".into(),
            description: String::new(),
            mac: None,
            kind: AdapterKind::Ethernet,
            up: true,
            ipv4: vec!["192.168.137.1/24".parse().unwrap()],
            gateways: vec![],
            dhcp_enabled: false,
            dns: vec![],
            forwarding: None,
            ics: ics.then_some(IcsRole::Private),
            virtual_adapter: false,
        }
    }

    impl NetChanger for Fake {
        fn report(&self) -> NetworkReport {
            NetworkReport {
                adapters: Ok(vec![adapter(*self.ics_on.borrow())]),
                ics_error: None,
                udp67: Ok(vec![]),
                netnat: Ok(vec![]),
                neighbors: Ok(vec![]),
            }
        }
        fn ics_shares(&self) -> Result<Vec<IcsShare>, String> {
            Ok(if *self.ics_on.borrow() {
                vec![
                    IcsShare {
                        guid: "{UP}".into(),
                        name: "乙太網路".into(),
                        role: IcsRole::Public,
                    },
                    IcsShare {
                        guid: "{NAS}".into(),
                        name: "10G".into(),
                        role: IcsRole::Private,
                    },
                ]
            } else {
                vec![]
            })
        }
        fn ics_set(&self, guid: &str, on: Option<IcsRole>) -> Result<(), String> {
            self.act(format!("ics {guid} {on:?}"))?;
            *self.ics_on.borrow_mut() = on.is_some();
            Ok(())
        }
        fn set_static(&self, i: u32, c: Ipv4Cidr) -> Result<(), String> {
            self.act(format!("static {i} {c}"))
        }
        fn set_dhcp(&self, i: u32) -> Result<(), String> {
            self.act(format!("dhcp {i}"))
        }
        fn remove_ipv4(&self, i: u32, a: Ipv4Addr) -> Result<(), String> {
            self.act(format!("remove {i} {a}"))
        }
        fn firewall_add(&self, n: &str, a: &str, _t: Option<u16>, _u: Option<u16>) -> Result<(), String> {
            self.act(format!("fw+ {n} {a}"))
        }
        fn firewall_remove(&self, n: &str) -> Result<(), String> {
            self.act(format!("fw- {n}"))
        }
        fn nat_add(&self, n: &str, p: Ipv4Cidr) -> Result<(), String> {
            self.act(format!("nat+ {n} {p}"))
        }
        fn nat_remove(&self, n: &str) -> Result<(), String> {
            self.act(format!("nat- {n}"))
        }
        fn restart_adapter(&self, i: u32) -> Result<(), String> {
            self.act(format!("restart {i}"))
        }
        fn link_up(&self, _i: u32) -> bool {
            true
        }
        fn sleep(&self, _d: std::time::Duration) {}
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

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nlm-netmode-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn full_cycle_like_the_manual_test() {
        let dir = tmpdir("cycle");
        let nm = NetMode::new(&dir);
        let fake = Fake::default();
        *fake.ics_on.borrow_mut() = true;

        let done = nm.apply(&cfg(NetworkMode::ManagedWithNat), vec![], &fake).unwrap();
        assert_eq!(done.len(), 5, "{done:?}");
        assert_eq!(
            *fake.log.borrow(),
            vec![
                "ics {NAS} None",
                "ics {UP} None",
                "static 22 192.168.137.1/24",
                "fw+ NasLanManager-DHCP 10G",
                "nat+ NasLanManager-NAT 192.168.137.0/24",
                "restart 22",
            ]
        );
        assert_eq!(nm.journal().steps.len(), 4);
        // Applying again changes nothing.
        assert!(nm
            .apply(&cfg(NetworkMode::ManagedWithNat), vec![], &fake)
            .unwrap()
            .is_empty());

        fake.log.borrow_mut().clear();
        nm.apply(&cfg(NetworkMode::Off), vec![], &fake).unwrap();
        assert_eq!(
            *fake.log.borrow(),
            vec![
                "nat- NasLanManager-NAT",
                "fw- NasLanManager-DHCP",
                "dhcp 22",
                "remove 22 192.168.137.1",
                "ics {UP} Some(Public)",
                "ics {NAS} Some(Private)",
                "restart 22",
            ]
        );
        assert_eq!(nm.journal(), Journal::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nat_only_change_does_not_restart_the_adapter() {
        let dir = tmpdir("natonly");
        let nm = NetMode::new(&dir);
        let fake = Fake::default();
        nm.apply(&cfg(NetworkMode::ManagedOnly), vec![], &fake).unwrap();
        fake.log.borrow_mut().clear();
        let done = nm.apply(&cfg(NetworkMode::ManagedWithNat), vec![], &fake).unwrap();
        assert_eq!(*fake.log.borrow(), vec!["nat+ NasLanManager-NAT 192.168.137.0/24"]);
        assert_eq!(done.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn steps_are_recorded_before_they_run() {
        let dir = tmpdir("wal");
        let nm = NetMode::new(&dir);
        let seen = RefCell::new(Vec::new());
        struct Peek<'a> {
            inner: Fake,
            nm: &'a NetMode,
            seen: &'a RefCell<Vec<usize>>,
        }
        impl NetChanger for Peek<'_> {
            fn report(&self) -> NetworkReport {
                self.inner.report()
            }
            fn ics_shares(&self) -> Result<Vec<IcsShare>, String> {
                self.inner.ics_shares()
            }
            fn ics_set(&self, g: &str, on: Option<IcsRole>) -> Result<(), String> {
                // "Crash" point: the journal must already hold the ICS step.
                self.seen.borrow_mut().push(self.nm.journal().steps.len());
                self.inner.ics_set(g, on)
            }
            fn set_static(&self, i: u32, c: Ipv4Cidr) -> Result<(), String> {
                self.seen.borrow_mut().push(self.nm.journal().steps.len());
                self.inner.set_static(i, c)
            }
            fn set_dhcp(&self, i: u32) -> Result<(), String> {
                self.inner.set_dhcp(i)
            }
            fn remove_ipv4(&self, i: u32, a: Ipv4Addr) -> Result<(), String> {
                self.inner.remove_ipv4(i, a)
            }
            fn firewall_add(&self, n: &str, a: &str, t: Option<u16>, u: Option<u16>) -> Result<(), String> {
                self.inner.firewall_add(n, a, t, u)
            }
            fn firewall_remove(&self, n: &str) -> Result<(), String> {
                self.inner.firewall_remove(n)
            }
            fn nat_add(&self, n: &str, p: Ipv4Cidr) -> Result<(), String> {
                self.inner.nat_add(n, p)
            }
            fn nat_remove(&self, n: &str) -> Result<(), String> {
                self.inner.nat_remove(n)
            }
            fn restart_adapter(&self, i: u32) -> Result<(), String> {
                self.inner.restart_adapter(i)
            }
            fn link_up(&self, i: u32) -> bool {
                self.inner.link_up(i)
            }
            fn sleep(&self, _d: std::time::Duration) {}
        }
        let peek = Peek {
            inner: Fake::default(),
            nm: &nm,
            seen: &seen,
        };
        *peek.inner.ics_on.borrow_mut() = true;
        nm.apply(&cfg(NetworkMode::ManagedOnly), vec![], &peek).unwrap();
        // ICS off ran with 1 step recorded (twice: two connections), static with 2.
        assert_eq!(*seen.borrow(), vec![1, 1, 2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undoing_ics_twice_is_harmless() {
        let dir = tmpdir("idem");
        let nm = NetMode::new(&dir);
        let fake = Fake::default();
        *fake.ics_on.borrow_mut() = true;
        nm.apply(&cfg(NetworkMode::ManagedOnly), vec![], &fake).unwrap();
        // Someone turned ICS back on by hand: the revert must not fail or toggle it.
        *fake.ics_on.borrow_mut() = true;
        fake.log.borrow_mut().clear();
        nm.revert(&fake).unwrap();
        assert!(
            !fake.log.borrow().iter().any(|l| l.starts_with("ics")),
            "{:?}",
            fake.log.borrow()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_rolls_back_this_run() {
        let dir = tmpdir("rollback");
        let nm = NetMode::new(&dir);
        let fake = Fake {
            fail_on: Some("nat+"),
            ..Default::default()
        };
        *fake.ics_on.borrow_mut() = true;
        let e = nm.apply(&cfg(NetworkMode::ManagedWithNat), vec![], &fake).unwrap_err();
        assert!(e.contains("NetNat") && e.contains("已復原"), "{e}");
        // Everything undone: ICS back on, journal empty.
        assert!(*fake.ics_on.borrow());
        assert_eq!(nm.journal(), Journal::default());
        let log = fake.log.borrow();
        assert_eq!(log.last().map(String::as_str), Some("ics {NAS} Some(Private)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revert_for_uninstall() {
        let dir = tmpdir("revert");
        let nm = NetMode::new(&dir);
        let fake = Fake::default();
        nm.apply(&cfg(NetworkMode::ManagedOnly), vec![], &fake).unwrap();
        fake.log.borrow_mut().clear();
        let done = nm.revert(&fake).unwrap();
        assert_eq!(done.len(), 3, "{done:?}");
        // The adapter already had this static address before (no ICS, no DHCP client): it is
        // put back as it was, not switched to DHCP.
        assert_eq!(
            *fake.log.borrow(),
            vec!["fw- NasLanManager-DHCP", "static 22 192.168.137.1/24", "restart 22"]
        );
        // Nothing left: reverting again is a no-op.
        assert!(nm.revert(&fake).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
