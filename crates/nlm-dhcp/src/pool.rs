use nlm_core::config::{normalize_mac, DhcpConfig};
use std::collections::HashMap;
use std::net::Ipv4Addr;

/// How long an OFFER holds an address before it is free again.
pub const OFFER_HOLD_SECS: u64 = 60;
/// An address declined by a client (conflict) is not handed out for this long.
pub const PROBATION_SECS: u64 = 3_600;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PoolError {
    #[error("range start {0} is after range end {1}")]
    InvertedRange(Ipv4Addr, Ipv4Addr),
    #[error("{0} is outside the subnet {1}/{2}")]
    OutsideSubnet(Ipv4Addr, Ipv4Addr, u8),
    #[error("the host address {0} lies inside the dynamic range")]
    HostInRange(Ipv4Addr),
    #[error("invalid MAC address '{0}'")]
    BadMac(String),
    #[error("prefix length {0} is not usable (must be 8..=30)")]
    BadPrefix(u8),
}

/// The request cannot be granted; the server answers DHCPNAK.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nak;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Offered,
    Bound,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Lease {
    pub mac: String,
    pub ip: Ipv4Addr,
    pub state: LeaseState,
    /// Unix seconds.
    pub expires_at: u64,
}

#[derive(Debug)]
pub struct Pool {
    host: Ipv4Addr,
    prefix: u8,
    start: u32,
    end: u32,
    lease_secs: u32,
    whitelist_only: bool,
    allowed: Vec<String>,
    /// mac -> reserved ip
    reservations: HashMap<String, Ipv4Addr>,
    /// mac -> lease
    leases: HashMap<String, Lease>,
    /// ip -> until (unix secs)
    probation: HashMap<Ipv4Addr, u64>,
}

fn mask(prefix: u8) -> u32 {
    u32::MAX << (32 - prefix as u32)
}

impl Pool {
    pub fn new(cfg: &DhcpConfig, host: Ipv4Addr, prefix: u8) -> Result<Self, PoolError> {
        if !(8..=30).contains(&prefix) {
            return Err(PoolError::BadPrefix(prefix));
        }
        let (start, end) = (u32::from(cfg.range_start), u32::from(cfg.range_end));
        if start > end {
            return Err(PoolError::InvertedRange(cfg.range_start, cfg.range_end));
        }
        let m = mask(prefix);
        let net = u32::from(host) & m;
        let in_subnet = |ip: Ipv4Addr| {
            let v = u32::from(ip);
            v & m == net && v != net && v != net | !m
        };
        for ip in [cfg.range_start, cfg.range_end] {
            if !in_subnet(ip) {
                return Err(PoolError::OutsideSubnet(ip, host, prefix));
            }
        }
        if (start..=end).contains(&u32::from(host)) {
            return Err(PoolError::HostInRange(host));
        }
        let mut reservations = HashMap::new();
        for r in &cfg.reservations {
            let mac = normalize_mac(&r.mac).ok_or_else(|| PoolError::BadMac(r.mac.clone()))?;
            if !in_subnet(r.ip) || r.ip == host {
                return Err(PoolError::OutsideSubnet(r.ip, host, prefix));
            }
            reservations.insert(mac, r.ip);
        }
        let allowed = cfg
            .allowed_macs
            .iter()
            .map(|m| normalize_mac(m).ok_or_else(|| PoolError::BadMac(m.clone())))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            host,
            prefix,
            start,
            end,
            lease_secs: cfg.lease_secs.max(60),
            whitelist_only: cfg.whitelist_only,
            allowed,
            reservations,
            leases: HashMap::new(),
            probation: HashMap::new(),
        })
    }

    pub fn host(&self) -> Ipv4Addr {
        self.host
    }

    pub fn subnet_mask(&self) -> Ipv4Addr {
        Ipv4Addr::from(mask(self.prefix))
    }

    pub fn lease_secs(&self) -> u32 {
        self.lease_secs
    }

    pub fn leases(&self) -> impl Iterator<Item = &Lease> {
        self.leases.values()
    }

    /// Restores leases persisted by the service (expired ones are dropped).
    pub fn restore(&mut self, leases: impl IntoIterator<Item = Lease>, now: u64) {
        for l in leases {
            if l.expires_at > now && l.state == LeaseState::Bound && self.may_hold(&l.mac, l.ip) {
                self.leases.insert(l.mac.clone(), l);
            }
        }
    }

    /// Whether this client may receive any address at all.
    pub fn is_allowed(&self, mac: &str) -> bool {
        !self.whitelist_only || self.reservations.contains_key(mac) || self.allowed.iter().any(|m| m == mac)
    }

    fn in_range(&self, ip: Ipv4Addr) -> bool {
        (self.start..=self.end).contains(&u32::from(ip))
    }

    /// Whether `mac` may hold `ip` (its reservation, or a free dynamic address).
    fn may_hold(&self, mac: &str, ip: Ipv4Addr) -> bool {
        match self.reservations.get(mac) {
            Some(r) => *r == ip,
            None => self.in_range(ip) && !self.reservations.values().any(|r| *r == ip),
        }
    }

    fn taken_by_other(&self, mac: &str, ip: Ipv4Addr, now: u64) -> bool {
        self.leases
            .values()
            .any(|l| l.ip == ip && l.mac != mac && l.expires_at > now)
            || self.probation.get(&ip).is_some_and(|until| *until > now)
    }

    /// Picks an address for DISCOVER. None = no answer (not allowed or pool exhausted).
    pub fn offer(&mut self, mac: &str, requested: Option<Ipv4Addr>, now: u64) -> Option<Ipv4Addr> {
        if !self.is_allowed(mac) {
            return None;
        }
        self.probation.retain(|_, until| *until > now);
        let ip = if let Some(r) = self.reservations.get(mac).copied() {
            // A reservation wins even over a stale dynamic lease of somebody else.
            r
        } else if let Some(l) = self.leases.get(mac).filter(|l| self.may_hold(mac, l.ip)) {
            l.ip
        } else if let Some(req) = requested.filter(|ip| self.may_hold(mac, *ip) && !self.taken_by_other(mac, *ip, now))
        {
            req
        } else {
            (self.start..=self.end)
                .map(Ipv4Addr::from)
                .find(|ip| self.may_hold(mac, *ip) && !self.taken_by_other(mac, *ip, now))?
        };
        let keep_bound = self
            .leases
            .get(mac)
            .is_some_and(|l| l.ip == ip && l.state == LeaseState::Bound && l.expires_at > now);
        if !keep_bound {
            self.leases.insert(
                mac.to_string(),
                Lease {
                    mac: mac.to_string(),
                    ip,
                    state: LeaseState::Offered,
                    expires_at: now + OFFER_HOLD_SECS,
                },
            );
        }
        Some(ip)
    }

    /// Handles REQUEST for `ip`. Ok = ACK with the bound lease, Err = NAK.
    pub fn request(&mut self, mac: &str, ip: Ipv4Addr, now: u64) -> Result<Lease, Nak> {
        if !self.is_allowed(mac) || !self.may_hold(mac, ip) || self.taken_by_other(mac, ip, now) {
            return Err(Nak);
        }
        let lease = Lease {
            mac: mac.to_string(),
            ip,
            state: LeaseState::Bound,
            expires_at: now + self.lease_secs as u64,
        };
        self.leases.insert(mac.to_string(), lease.clone());
        Ok(lease)
    }

    pub fn release(&mut self, mac: &str, ip: Ipv4Addr) {
        if self.leases.get(mac).is_some_and(|l| l.ip == ip) {
            self.leases.remove(mac);
        }
    }

    /// The client found the address in use (ARP conflict). Only the client that was offered
    /// or given `ip` may decline it; a decline from anyone else is ignored, so a host on the
    /// link cannot put another client's address on probation.
    pub fn decline(&mut self, mac: &str, ip: Ipv4Addr, now: u64) {
        if !self.leases.get(mac).is_some_and(|l| l.ip == ip) {
            return;
        }
        self.release(mac, ip);
        self.probation.insert(ip, now + PROBATION_SECS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::config::Reservation;

    const NAS: &str = "00:08:9b:11:22:33";
    const OTHER: &str = "00:08:9b:44:55:66";

    fn cfg(whitelist: bool) -> DhcpConfig {
        DhcpConfig {
            range_start: Ipv4Addr::new(10, 77, 0, 100),
            range_end: Ipv4Addr::new(10, 77, 0, 101),
            lease_secs: 3600,
            whitelist_only: whitelist,
            allowed_macs: vec![OTHER.into()],
            reservations: vec![Reservation {
                mac: NAS.to_uppercase(),
                ip: Ipv4Addr::new(10, 77, 0, 92),
                label: "QNAP".into(),
            }],
        }
    }

    fn pool(whitelist: bool) -> Pool {
        Pool::new(&cfg(whitelist), Ipv4Addr::new(10, 77, 0, 1), 24).unwrap()
    }

    #[test]
    fn reservation_wins() {
        let mut p = pool(true);
        assert_eq!(
            p.offer(NAS, Some(Ipv4Addr::new(10, 77, 0, 100)), 0),
            Some(Ipv4Addr::new(10, 77, 0, 92))
        );
        assert!(p.request(NAS, Ipv4Addr::new(10, 77, 0, 92), 0).is_ok());
        assert!(p.request(NAS, Ipv4Addr::new(10, 77, 0, 100), 0).is_err());
    }

    #[test]
    fn whitelist_blocks_unknown() {
        let mut p = pool(true);
        assert_eq!(p.offer("de:ad:be:ef:00:01", None, 0), None);
        let mut open = pool(false);
        assert_eq!(
            open.offer("de:ad:be:ef:00:01", None, 0),
            Some(Ipv4Addr::new(10, 77, 0, 100))
        );
    }

    #[test]
    fn dynamic_allocation_and_exhaustion() {
        let mut p = pool(false);
        assert_eq!(p.offer(OTHER, None, 0), Some(Ipv4Addr::new(10, 77, 0, 100)));
        p.request(OTHER, Ipv4Addr::new(10, 77, 0, 100), 0).unwrap();
        assert_eq!(
            p.offer("aa:aa:aa:aa:aa:01", None, 0),
            Some(Ipv4Addr::new(10, 77, 0, 101))
        );
        assert_eq!(p.offer("aa:aa:aa:aa:aa:02", None, 0), None);
        // Offer hold expires.
        assert_eq!(
            p.offer("aa:aa:aa:aa:aa:02", None, OFFER_HOLD_SECS + 1),
            Some(Ipv4Addr::new(10, 77, 0, 101))
        );
    }

    #[test]
    fn renew_keeps_address_and_conflicts_nak() {
        let mut p = pool(false);
        p.request(OTHER, Ipv4Addr::new(10, 77, 0, 101), 0).unwrap();
        assert_eq!(p.offer(OTHER, None, 10), Some(Ipv4Addr::new(10, 77, 0, 101)));
        assert!(p
            .request("aa:aa:aa:aa:aa:01", Ipv4Addr::new(10, 77, 0, 101), 10)
            .is_err());
    }

    #[test]
    fn decline_puts_address_on_probation() {
        let mut p = pool(false);
        assert_eq!(p.offer(OTHER, None, 0), Some(Ipv4Addr::new(10, 77, 0, 100)));
        p.decline(OTHER, Ipv4Addr::new(10, 77, 0, 100), 0);
        assert_eq!(p.offer(OTHER, None, 1), Some(Ipv4Addr::new(10, 77, 0, 101)));
    }

    /// DHCPDECLINE carries no proof: only the client that was given the address may decline
    /// it. Anyone else on the link must not be able to lock the NAS out of its reservation.
    #[test]
    fn decline_from_a_stranger_is_ignored() {
        let nas_ip = Ipv4Addr::new(10, 77, 0, 92);
        let mut p = pool(false);
        p.decline("de:ad:be:ef:00:01", nas_ip, 0);
        assert!(p.request(NAS, nas_ip, 1).is_ok());
        // Not even with a lease of its own on another address.
        let mut p = pool(false);
        assert_eq!(p.offer(OTHER, None, 0), Some(Ipv4Addr::new(10, 77, 0, 100)));
        p.decline(OTHER, nas_ip, 0);
        assert!(p.request(NAS, nas_ip, 1).is_ok());
        // An address nobody was given stays free too.
        let mut p = pool(false);
        p.decline(OTHER, Ipv4Addr::new(10, 77, 0, 100), 0);
        assert_eq!(p.offer(OTHER, None, 1), Some(Ipv4Addr::new(10, 77, 0, 100)));
    }

    #[test]
    fn validation() {
        let mut c = cfg(true);
        c.range_start = Ipv4Addr::new(10, 77, 1, 5);
        c.range_end = Ipv4Addr::new(10, 77, 1, 9);
        assert!(matches!(
            Pool::new(&c, Ipv4Addr::new(10, 77, 0, 1), 24),
            Err(PoolError::OutsideSubnet(..))
        ));
        assert!(matches!(
            Pool::new(&cfg(true), Ipv4Addr::new(10, 77, 0, 100), 24),
            Err(PoolError::HostInRange(_))
        ));
    }
}
