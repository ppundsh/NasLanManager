//! The SNMP trap receiver (M4): SNMPv1 Trap and SNMPv2c Trap / Inform on UDP, on the direct
//! link's host address while the link is managed and the receiver is on. The community must
//! match; senders must be on the allow list (see [`crate::access`]). Informs are acknowledged.
//!
//! SNMPv3 traps with the user-based security model ([`nlm_core::usm`]): the user name and the
//! configured security level must match, the digest is checked with keys localized to the
//! sender's engine, and replays are refused (time window per engine, plus recently seen
//! digests). v3 informs need this receiver as authoritative engine and are refused.

use crate::access::{Guard, Policy as Access, Verdict};
use crate::app::App;
use crate::now;
use log::{debug, info, warn};
use nlm_core::config::AppConfig;
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_core::smtp::{SmtpState, SnmpV3Status, SyslogStatus};
use nlm_ipc::Event;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{watch, Notify};
use tokio::task::JoinHandle;

const RECHECK: Duration = Duration::from_secs(5);
const RATE_PER_MINUTE: u32 = 30;
const MAX_DATAGRAM: usize = 64 * 1024;

// ---------------------------------------------------------------------------------- BER

pub use nlm_core::snmp::{build_v2c_trap, int_bytes, tlv};
use nlm_core::snmp::{int, Reader};
use nlm_core::usm::{self, AuthProtocol, Keys, PrivProtocol, Refusal};
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Int(i64),
    Bytes(Vec<u8>),
    Null,
    Oid(Vec<u32>),
    Ip(Ipv4Addr),
    /// Counter32, Gauge32, Counter64, TimeTicks (unsigned application types).
    Unsigned(u64),
    Other(u8, Vec<u8>),
}

impl Value {
    pub fn text(&self) -> String {
        match self {
            Value::Int(v) => v.to_string(),
            Value::Unsigned(v) => v.to_string(),
            Value::Bytes(b) => match std::str::from_utf8(b) {
                Ok(s) if s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t') => s.to_string(),
                _ => b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(":"),
            },
            Value::Null => "null".into(),
            Value::Oid(o) => oid_text(o),
            Value::Ip(ip) => ip.to_string(),
            Value::Other(t, b) => format!("[{t:#04x}] {} bytes", b.len()),
        }
    }

    /// Printable text (for titles).
    fn readable(&self) -> Option<String> {
        match self {
            Value::Bytes(b) => std::str::from_utf8(b)
                .ok()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t'))
                .map(str::to_string),
            _ => None,
        }
    }
}

pub fn oid_text(o: &[u32]) -> String {
    o.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
}

fn unsigned(b: &[u8]) -> Option<u64> {
    if b.len() > 9 {
        return None;
    }
    Some(b.iter().fold(0u64, |v, x| (v << 8) | *x as u64))
}

fn oid(b: &[u8]) -> Option<Vec<u32>> {
    let (&first, rest) = b.split_first()?;
    let mut out = vec![(first / 40) as u32, (first % 40) as u32];
    let mut v: u32 = 0;
    for &x in rest {
        v = v.checked_mul(128)? | (x & 0x7f) as u32;
        if x & 0x80 == 0 {
            out.push(v);
            v = 0;
        }
    }
    Some(out)
}

fn value(tag: u8, b: &[u8]) -> Value {
    match tag {
        0x02 => int(b).map(Value::Int).unwrap_or(Value::Other(tag, b.to_vec())),
        0x04 => Value::Bytes(b.to_vec()),
        0x05 => Value::Null,
        0x06 => oid(b).map(Value::Oid).unwrap_or(Value::Other(tag, b.to_vec())),
        0x40 if b.len() == 4 => Value::Ip(Ipv4Addr::new(b[0], b[1], b[2], b[3])),
        0x41 | 0x42 | 0x43 | 0x46 => unsigned(b)
            .map(Value::Unsigned)
            .unwrap_or(Value::Other(tag, b.to_vec())),
        _ => Value::Other(tag, b.to_vec()),
    }
}

/// A received trap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trap {
    /// 0 = v1, 1 = v2c, 3 = v3.
    pub version: i64,
    pub community: Vec<u8>,
    /// v1: enterprise.generic.specific as an OID-like path; v2c: snmpTrapOID.
    pub trap_oid: Vec<u32>,
    /// v1 generic-trap (0 coldStart … 6 enterpriseSpecific).
    pub generic: Option<i64>,
    pub agent: Option<Ipv4Addr>,
    pub varbinds: Vec<(Vec<u32>, Value)>,
    /// Inform: the request id to acknowledge.
    pub inform: Option<i64>,
    /// SNMPv3: authenticated / encrypted, and the sender's engine ID.
    pub authenticated: bool,
    pub encrypted: bool,
    pub engine: Option<Vec<u8>>,
}

const SNMP_TRAP_OID: [u32; 11] = [1, 3, 6, 1, 6, 3, 1, 1, 4, 1, 0];
const SYS_UPTIME: [u32; 9] = [1, 3, 6, 1, 2, 1, 1, 3, 0];

fn varbind_list(p: &mut Reader) -> Option<Vec<(Vec<u32>, Value)>> {
    let list = p.expect(0x30)?;
    let mut l = Reader::new(list);
    let mut out = Vec::new();
    while !l.done() {
        let vb = l.expect(0x30)?;
        let mut v = Reader::new(vb);
        let name = oid(v.expect(0x06)?)?;
        let (t, val) = v.tlv()?;
        out.push((name, value(t, val)));
    }
    Some(out)
}

/// The version of an SNMP message.
pub fn version(b: &[u8]) -> Option<i64> {
    let msg = Reader::new(b).expect(0x30)?;
    Reader::new(msg).expect(0x02).and_then(int)
}

/// Parses an SNMPv1 / v2c message. Err(version) for messages it cannot handle (v3, other
/// PDUs).
pub fn parse(b: &[u8]) -> Result<Trap, Option<i64>> {
    let mut top = Reader::new(b);
    let msg = top.expect(0x30).ok_or(None)?;
    let mut r = Reader::new(msg);
    let version = r.expect(0x02).and_then(int).ok_or(None)?;
    if version == 3 {
        return Err(Some(3));
    }
    let community = r.expect(0x04).ok_or(Some(version))?.to_vec();
    let (pdu_tag, pdu) = r.tlv().ok_or(Some(version))?;
    pdu_trap(version, community, pdu_tag, pdu)
}

/// A trap from its PDU. `version` 3 takes v2 PDUs.
fn pdu_trap(version: i64, community: Vec<u8>, pdu_tag: u8, pdu: &[u8]) -> Result<Trap, Option<i64>> {
    let mut p = Reader::new(pdu);
    match (version, pdu_tag) {
        // SNMPv1 Trap-PDU.
        (0, 0xa4) => {
            let enterprise = p.expect(0x06).and_then(oid).ok_or(Some(0))?;
            let agent = p
                .expect(0x40)
                .filter(|a| a.len() == 4)
                .map(|a| Ipv4Addr::new(a[0], a[1], a[2], a[3]));
            let generic = p.expect(0x02).and_then(int).ok_or(Some(0))?;
            let specific = p.expect(0x02).and_then(int).ok_or(Some(0))?;
            let _ticks = p.tlv().ok_or(Some(0))?;
            let varbinds = varbind_list(&mut p).ok_or(Some(0))?;
            let mut trap_oid = enterprise;
            if generic == 6 {
                trap_oid.push(0);
                trap_oid.push(specific.max(0) as u32);
            }
            Ok(Trap {
                version,
                community,
                trap_oid,
                generic: Some(generic),
                agent,
                varbinds,
                inform: None,
                authenticated: false,
                encrypted: false,
                engine: None,
            })
        }
        // SNMPv2-Trap-PDU, InformRequest-PDU.
        (1 | 3, 0xa7) | (1 | 3, 0xa6) => {
            let request_id = p.expect(0x02).and_then(int).ok_or(Some(version))?;
            let _err = p.tlv().ok_or(Some(version))?;
            let _idx = p.tlv().ok_or(Some(version))?;
            let mut varbinds = varbind_list(&mut p).ok_or(Some(version))?;
            let trap_oid = varbinds
                .iter()
                .find(|(n, _)| n[..] == SNMP_TRAP_OID)
                .and_then(|(_, v)| match v {
                    Value::Oid(o) => Some(o.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            varbinds.retain(|(n, _)| n[..] != SNMP_TRAP_OID && n[..] != SYS_UPTIME);
            Ok(Trap {
                version,
                community,
                trap_oid,
                generic: None,
                agent: None,
                varbinds,
                inform: (pdu_tag == 0xa6).then_some(request_id),
                authenticated: false,
                encrypted: false,
                engine: None,
            })
        }
        (v, _) => Err(Some(v)),
    }
}

// ------------------------------------------------------------------------------ SNMPv3

/// The configured v3 user with its cached Ku (empty: password not stored).
#[derive(Clone, PartialEq, Eq)]
pub struct V3User {
    pub user: String,
    pub auth: AuthProtocol,
    pub privacy: PrivProtocol,
    pub auth_ku: Vec<u8>,
    pub priv_ku: Vec<u8>,
}

/// Messages from an engine whose time is more than this behind are refused (RFC 3414 §3.2).
const TIME_WINDOW: i64 = 150;
/// Digests remembered against exact replays within the time window.
const SEEN_SECS: i64 = 2 * TIME_WINDOW;
const SEEN_MAX: usize = 4096;
const ENGINES_MAX: usize = 64;

/// Per-socket replay protection.
#[derive(Default)]
pub struct Replay {
    /// engine ID → (latest boots, latest time, local time it was seen).
    engines: HashMap<Vec<u8>, (u32, u32, i64)>,
    seen: VecDeque<(i64, [u8; 12])>,
    /// Fingerprint of the v3 user the state belongs to (see [`Replay::follow`]).
    user: String,
}

/// Identifies a v3 user and its keys without storing them.
fn user_fingerprint(u: &V3User) -> String {
    let mut b = Vec::new();
    for part in [
        u.user.as_bytes(),
        format!("{:?}/{:?}", u.auth, u.privacy).as_bytes(),
        &u.auth_ku,
        &u.priv_ku,
    ] {
        b.extend_from_slice(&(part.len() as u32).to_be_bytes());
        b.extend_from_slice(part);
    }
    nlm_core::update_core::hex(&nlm_core::update_core::sha256(&b)[..16])
}

impl Replay {
    /// Starts over when the v3 user or its passwords changed (true then): a sender whose
    /// engine boots went back is otherwise refused for good, as the state survives restarts.
    pub fn follow(&mut self, u: &V3User) -> bool {
        let fp = user_fingerprint(u);
        if self.user == fp {
            return false;
        }
        *self = Self {
            user: fp,
            ..Self::default()
        };
        true
    }

    fn check(&mut self, engine: &[u8], boots: u32, time: u32, digest: &[u8], now: i64) -> Result<(), Refusal> {
        if boots >= i32::MAX as u32 {
            return Err(Refusal::NotInTimeWindow);
        }
        if let Some(&(lb, lt, at)) = self.engines.get(engine) {
            let estimate = lt as i64 + (now - at).max(0);
            if boots < lb || (boots == lb && (time as i64) < estimate - TIME_WINDOW) {
                return Err(Refusal::NotInTimeWindow);
            }
        }
        while self.seen.front().is_some_and(|(t, _)| *t < now - SEEN_SECS) || self.seen.len() > SEEN_MAX {
            self.seen.pop_front();
        }
        if self.seen.iter().any(|(_, d)| d[..] == *digest) {
            return Err(Refusal::Replayed);
        }
        Ok(())
    }

    /// The state as JSON, kept in the encrypted store so a restart does not forget it
    /// (otherwise any captured trap of any age would be accepted once after a restart).
    pub fn save(&self) -> Vec<u8> {
        use nlm_core::update_core::hex;
        let engines: Vec<_> = self
            .engines
            .iter()
            .map(|(id, (b, t, at))| serde_json::json!([hex(id), b, t, at]))
            .collect();
        let seen: Vec<_> = self
            .seen
            .iter()
            .map(|(at, d)| serde_json::json!([at, hex(d)]))
            .collect();
        serde_json::json!({ "user": self.user, "engines": engines, "seen": seen })
            .to_string()
            .into_bytes()
    }

    /// The state saved by [`Replay::save`]; anything unreadable counts as nothing known.
    pub fn load(bytes: &[u8], now: i64) -> Self {
        fn unhex(s: &str) -> Option<Vec<u8>> {
            if !s.len().is_multiple_of(2) || s.len() > 128 {
                return None;
            }
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
                .collect()
        }
        let mut r = Self::default();
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return r;
        };
        r.user = v["user"].as_str().unwrap_or_default().chars().take(64).collect();
        for e in v["engines"].as_array().into_iter().flatten().take(ENGINES_MAX) {
            let (Some(id), Some(b), Some(t), Some(at)) = (
                e[0].as_str().and_then(unhex),
                e[1].as_u64().and_then(|x| u32::try_from(x).ok()),
                e[2].as_u64().and_then(|x| u32::try_from(x).ok()),
                e[3].as_i64(),
            ) else {
                continue;
            };
            r.engines.insert(id, (b, t, at));
        }
        for s in v["seen"].as_array().into_iter().flatten().take(SEEN_MAX) {
            let (Some(at), Some(d)) = (
                s[0].as_i64(),
                s[1].as_str().and_then(unhex).and_then(|d| <[u8; 12]>::try_from(d).ok()),
            ) else {
                continue;
            };
            if at >= now - SEEN_SECS {
                r.seen.push_back((at, d));
            }
        }
        r
    }

    /// After the message was fully accepted.
    fn record(&mut self, engine: &[u8], boots: u32, time: u32, digest: &[u8], now: i64) {
        let e = self.engines.entry(engine.to_vec()).or_insert((boots, time, now));
        if boots > e.0 || (boots == e.0 && time >= e.1) {
            *e = (boots, time, now);
        }
        if self.engines.len() > ENGINES_MAX {
            if let Some(oldest) = self.engines.iter().min_by_key(|(_, v)| v.2).map(|(k, _)| k.clone()) {
                self.engines.remove(&oldest);
            }
        }
        if let Ok(d) = <[u8; 12]>::try_from(digest) {
            self.seen.push_back((now, d));
        }
    }
}

/// This receiver as an SNMP engine: authoritative for Informs, and for senders that
/// discover it first (RFC 3414 §4). The ID is kept; boots count the receiver's starts.
pub struct LocalEngine {
    pub id: Vec<u8>,
    pub boots: u32,
    started: i64,
    /// Reports sent (the counter value they carry).
    reports: u32,
    salt: u64,
}

const SECRET_ENGINE_ID: &str = "snmp.engine.id";
const SECRET_ENGINE_BOOTS: &str = "snmp.engine.boots";
/// [`Replay`] state of the SNMPv3 senders.
const SECRET_REPLAY: &str = "state.snmp.replay";

impl LocalEngine {
    pub fn new(id: Vec<u8>, boots: u32, now: i64) -> Self {
        Self {
            id,
            boots,
            started: now,
            reports: 0,
            salt: (now as u64) << 20,
        }
    }

    /// The kept ID (made once: net-snmp's enterprise, format "octets", 8 random bytes) and
    /// the next boot count.
    pub fn load(app: &App, now: i64) -> Self {
        let id = app
            .secret(SECRET_ENGINE_ID)
            .filter(|i| (5..=32).contains(&i.len()))
            .unwrap_or_else(|| {
                use ring::rand::SecureRandom;
                let mut r = [0u8; 8];
                let _ = ring::rand::SystemRandom::new().fill(&mut r);
                let mut id = vec![0x80, 0x00, 0x1f, 0x88, 0x05];
                id.extend_from_slice(&r);
                let _ = app.set_secret(SECRET_ENGINE_ID, Some(&id));
                id
            });
        let boots = app
            .secret(SECRET_ENGINE_BOOTS)
            .and_then(|b| String::from_utf8_lossy(&b).trim().parse::<u32>().ok())
            .unwrap_or(0)
            .saturating_add(1)
            .min(i32::MAX as u32 - 1);
        let _ = app.set_secret(SECRET_ENGINE_BOOTS, Some(boots.to_string().as_bytes()));
        Self::new(id, boots, now)
    }

    pub fn time(&self, now: i64) -> u32 {
        (now - self.started).clamp(0, i32::MAX as i64) as u32
    }

    fn next_report(&mut self) -> u32 {
        self.reports = self.reports.wrapping_add(1);
        self.reports
    }

    fn next_salt(&mut self) -> [u8; 8] {
        self.salt = self.salt.wrapping_add(1);
        self.salt.to_be_bytes()
    }
}

/// Checks and opens an SNMPv3 trap.
pub fn receive_v3(b: &[u8], u: &V3User, replay: &mut Replay, now: i64) -> Result<Trap, Refusal> {
    receive_v3_as(b, u, replay, now, None, &mut None)
}

/// [`receive_v3`] with this receiver's engine: messages that use its ID (Informs, and
/// Traps from senders that discovered it) are checked against its boots and time; `reply`
/// gets what to send back (the Response to an Inform, or a Report with our time).
pub fn receive_v3_as(
    b: &[u8],
    u: &V3User,
    replay: &mut Replay,
    now: i64,
    mut engine: Option<&mut LocalEngine>,
    reply: &mut Option<Vec<u8>>,
) -> Result<Trap, Refusal> {
    let m = usm::parse(b)?;
    let ours = engine.as_ref().is_some_and(|e| e.id == m.engine_id);
    if m.user != u.user.trim().as_bytes() {
        return Err(Refusal::UnknownUser);
    }
    let (auth, privacy) = m.level();
    let want_auth = u.auth != AuthProtocol::None;
    let want_priv = want_auth && u.privacy != PrivProtocol::None;
    if (want_auth && !auth) || (want_priv && !privacy) {
        return Err(Refusal::Level);
    }
    // Stronger than configured: no keys to check it with.
    if (auth && !want_auth) || (privacy && !want_priv) {
        return Err(Refusal::UnsupportedLevel);
    }
    let keys = if auth {
        if u.auth_ku.is_empty() || (privacy && u.priv_ku.is_empty()) {
            return Err(Refusal::NoKey);
        }
        let k = Keys::localized(u.auth, &u.auth_ku, u.privacy, &u.priv_ku, m.engine_id);
        if !m.authentic(b, &k) {
            return Err(Refusal::WrongDigest);
        }
        // Our own engine: within 150 s of our time, else tell the sender our time.
        if let (true, Some(e)) = (ours, engine.as_deref_mut()) {
            let our_time = e.time(now);
            if m.boots != e.boots || (m.time as i64 - our_time as i64).abs() > TIME_WINDOW {
                let req = m
                    .scoped_pdu(Some(&k))
                    .ok()
                    .and_then(|s| usm::scoped_request_id(&s))
                    .unwrap_or(vec![0]);
                let count = e.next_report();
                *reply = usm::time_window_report(&m, &k, &req, &e.id, e.boots, our_time, count);
                return Err(Refusal::NotInTimeWindow);
            }
        }
        replay.check(m.engine_id, m.boots, m.time, m.auth_params, now)?;
        Some(k)
    } else {
        None
    };
    let bad = if privacy {
        Refusal::Decryption
    } else {
        Refusal::Malformed
    };
    let scoped = m.scoped_pdu(keys.as_ref())?;
    let (tag, pdu) = usm::scoped_pdu(&scoped).ok_or(bad)?;
    // An Inform is sent to us as the authoritative engine and is answered (once accepted).
    let answer = if tag == 0xa6 {
        let Some(e) = engine.filter(|_| ours) else {
            return Err(Refusal::Inform);
        };
        let salt = e.next_salt();
        usm::inform_response(&m, keys.as_ref(), pdu, &e.id, e.boots, e.time(now), salt)
    } else {
        None
    };
    let mut t = pdu_trap(3, m.user.to_vec(), if tag == 0xa6 { 0xa7 } else { tag }, pdu).map_err(|_| bad)?;
    if answer.is_some() {
        *reply = answer;
    }
    if auth {
        replay.record(m.engine_id, m.boots, m.time, m.auth_params, now);
    }
    t.authenticated = auth;
    t.encrypted = privacy;
    t.engine = Some(m.engine_id.to_vec());
    Ok(t)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The Response-PDU acknowledging an Inform (RFC 3416 §4.2.7: same varbinds).
pub fn inform_ack(original: &[u8]) -> Option<Vec<u8>> {
    let mut top = Reader::new(original);
    let msg = top.expect(0x30)?;
    let mut r = Reader::new(msg);
    let version = r.expect(0x02)?;
    let community = r.expect(0x04)?;
    let pdu = r.expect(0xa6)?;
    let mut p = Reader::new(pdu);
    let req = p.expect(0x02)?;
    p.tlv()?;
    p.tlv()?;
    let (_, vbs) = p.tlv()?;
    let mut body = tlv(0x02, req);
    body.extend(tlv(0x02, &int_bytes(0)));
    body.extend(tlv(0x02, &int_bytes(0)));
    body.extend(tlv(0x30, vbs));
    let mut m = tlv(0x02, version);
    m.extend(tlv(0x04, community));
    m.extend(tlv(0xa2, &body));
    Some(tlv(0x30, &m))
}

/// QNAP's enterprise number (NAS-MIB).
const QNAP: [u32; 7] = [1, 3, 6, 1, 4, 1, 24681];

pub fn to_notification(t: &Trap, peer: IpAddr, received_at: i64) -> NewNotification {
    let texts: Vec<String> = t.varbinds.iter().filter_map(|(_, v)| v.readable()).collect();
    let name = match t.generic {
        Some(0) => "coldStart".to_string(),
        Some(1) => "warmStart".to_string(),
        Some(2) => "linkDown".to_string(),
        Some(3) => "linkUp".to_string(),
        Some(4) => "authenticationFailure".to_string(),
        _ => oid_text(&t.trap_oid),
    };
    let title = texts
        .first()
        .and_then(|s| s.lines().next())
        .map(|s| s.chars().take(160).collect::<String>())
        .unwrap_or_else(|| format!("SNMP trap {name}"));
    let mut body = texts.join("\n");
    if !body.is_empty() {
        body.push_str("\n\n");
    }
    body.push_str(&format!("trap {name}\n"));
    for (n, v) in &t.varbinds {
        body.push_str(&format!("{} = {}\n", oid_text(n), v.text()));
    }
    // QNAP: …24681.….N with N 1 information, 2 warning, 4 error (NAS-MIB event traps);
    // otherwise the words in the text, or the standard generic traps.
    let by_text = nlm_smtp::convert::guess_severity(&title, &body);
    let qnap = t.trap_oid.starts_with(&QNAP);
    let severity = match (qnap, t.trap_oid.last(), t.generic) {
        (true, Some(4), _) => Severity::Error,
        (true, Some(2), _) => Severity::Warning,
        (_, _, Some(2) | Some(4)) => Severity::Warning,
        _ if by_text != Severity::Info => by_text,
        _ => Severity::Notice,
    };
    let host = t.agent.map(|a| a.to_string()).unwrap_or_else(|| peer.to_string());
    NewNotification {
        source: Source::Snmp,
        origin: format!("{host} ({peer})"),
        severity,
        title,
        body,
        tags: {
            let mut tags = vec![
                "snmp".to_string(),
                match t.version {
                    0 => "v1",
                    1 => "v2c",
                    _ => "v3",
                }
                .to_string(),
            ];
            if t.authenticated {
                tags.push("auth".into());
            }
            if t.encrypted {
                tags.push("encrypted".into());
            }
            tags
        },
        raw: None,
        dedupe_key: Some(format!("snmp:{host}:{}:{}", oid_text(&t.trap_oid), texts.join("|"))),
        received_at,
    }
    .clamp()
}

// ------------------------------------------------------------------------------ runtime

#[derive(Clone, Default)]
pub struct SnmpHandle {
    status: Arc<Mutex<SyslogStatus>>,
    nudge: Arc<Notify>,
    guard: Arc<Guard>,
    access: Arc<Mutex<Access>>,
    rate: Arc<Mutex<(i64, u32)>>,
    /// Set by an administrator: forget the SNMPv3 senders' boots / time (taken at the next
    /// v3 message).
    reset_replay: Arc<std::sync::atomic::AtomicBool>,
}

impl SnmpHandle {
    /// Forget what is known about SNMPv3 senders (a NAS whose engine boots went back after a
    /// reset is refused until then).
    pub fn reset_replay(&self) {
        self.reset_replay.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn status(&self) -> SyslogStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    fn allow(&self, now: i64) -> bool {
        let mut r = self.rate.lock().unwrap_or_else(|p| p.into_inner());
        if r.0 != now / 60 {
            *r = (now / 60, 0);
        }
        r.1 += 1;
        r.1 <= RATE_PER_MINUTE
    }
}

/// As [`update`], for counters a flood can drive (refused, filtered, rate limited): the
/// status changes every time, the event goes out at most once a second.
fn count(app: &App, h: &SnmpHandle, f: impl FnOnce(&mut SyslogStatus)) {
    let st = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut st);
        st.clone()
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    if h.guard.status_due("SNMP", now_ms) {
        let _ = app.event_sender().send(Event::Snmp(st));
    }
}

fn update(app: &App, h: &SnmpHandle, f: impl FnOnce(&mut SyslogStatus)) {
    let changed = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        (*st != before).then(|| st.clone())
    };
    if let Some(st) = changed {
        let _ = app.event_sender().send(Event::Snmp(st));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Listen {
    addr: SocketAddr,
    access: Access,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    Off,
    NotManaged,
    Listen(Listen),
}

impl Want {
    fn same_socket(&self, other: &Want) -> bool {
        match (self, other) {
            (Want::Listen(a), Want::Listen(b)) => a.addr == b.addr,
            (a, b) => a == b,
        }
    }
}

fn want(cfg: &AppConfig) -> Want {
    if !cfg.snmp.enabled {
        return Want::Off;
    }
    match cfg.snmp_port() {
        Some(port) => Want::Listen(Listen {
            addr: SocketAddr::from((cfg.network.host_address, port)),
            access: Access::from_config(cfg),
        }),
        None => Want::NotManaged,
    }
}

/// Settings applied in place (no new socket): community, v3 user, minimum severity.
#[derive(Clone, PartialEq, Eq)]
struct Settings {
    /// None: v1 / v2c refused.
    community: Option<String>,
    v3: Option<Arc<V3User>>,
    min: Severity,
    /// Answer SNMPv3 engine-discovery probes.
    answer_discovery: bool,
}

#[derive(Clone)]
struct Live(Arc<Mutex<Settings>>);

impl Live {
    fn new(s: Settings) -> Self {
        Self(Arc::new(Mutex::new(s)))
    }

    fn get(&self) -> Settings {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

pub const SECRET_V3_AUTH: &str = "snmp.v3.auth";
pub const SECRET_V3_PRIV: &str = "snmp.v3.priv";

/// Ku of each password, recomputed only when the protocol or a password changes (1 MB of
/// hashing each).
#[derive(Default)]
struct KuCache {
    key: Option<(AuthProtocol, Vec<u8>, Vec<u8>)>,
    ku: (Vec<u8>, Vec<u8>),
}

impl KuCache {
    fn get(&mut self, auth: AuthProtocol, auth_pw: Vec<u8>, priv_pw: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
        let k = (auth, auth_pw, priv_pw);
        if self.key.as_ref() != Some(&k) {
            self.ku = (usm::password_to_key(auth, &k.1), usm::password_to_key(auth, &k.2));
            self.key = Some(k);
        }
        self.ku.clone()
    }
}

fn settings(app: &App, cfg: &AppConfig, cache: &mut KuCache) -> Settings {
    let s = &cfg.snmp;
    let v3 = (s.v3.enabled() && s.v3.issue().is_none()).then(|| {
        let auth_pw = app.secret(SECRET_V3_AUTH).unwrap_or_default();
        let priv_pw = app.secret(SECRET_V3_PRIV).unwrap_or_default();
        let (auth_ku, priv_ku) = cache.get(s.v3.auth, auth_pw, priv_pw);
        Arc::new(V3User {
            user: s.v3.user.clone(),
            auth: s.v3.auth,
            privacy: s.v3.privacy,
            auth_ku,
            priv_ku,
        })
    });
    Settings {
        community: s.accept_community.then(|| s.community.clone()),
        v3,
        min: s.min_severity,
        answer_discovery: !s.v3.ignore_discovery,
    }
}

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> SnmpHandle {
    let h = SnmpHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut current: Option<(Want, Option<JoinHandle<()>>)> = None;
        let mut cache = KuCache::default();
        let live = Live::new(Settings {
            community: None,
            v3: None,
            min: Severity::Warning,
            answer_discovery: true,
        });
        loop {
            let cfg = app.config().await;
            let w = want(&cfg);
            if let Want::Listen(l) = &w {
                *h.access.lock().unwrap_or_else(|p| p.into_inner()) = l.access.clone();
                *live.0.lock().unwrap_or_else(|p| p.into_inner()) = settings(&app, &cfg, &mut cache);
            }
            // Which v3 passwords are stored (the settings page needs it even while off).
            let stored = |name| app.secret(name).is_some_and(|v| !v.is_empty());
            let (auth_set, priv_set) = (stored(SECRET_V3_AUTH), stored(SECRET_V3_PRIV));
            let user = cfg.snmp.v3.user.clone();
            update(&app, &h, |s| {
                s.udp_only = true;
                let same_user = s.v3.as_ref().is_some_and(|v| v.user == user);
                let last_engine = s.v3.as_ref().and_then(|v| v.last_engine.clone()).filter(|_| same_user);
                let discovery = s.v3.as_ref().map_or(0, |v| v.discovery);
                s.v3 = Some(SnmpV3Status {
                    user,
                    auth_set,
                    priv_set,
                    last_engine,
                    discovery,
                });
            });
            // A finished task is rebound (docs/security-review.zh-TW.md F3).
            if !matches!(&current, Some((cw, t)) if cw.same_socket(&w) && !t.as_ref().is_some_and(|t| t.is_finished()))
            {
                if let Some((_, Some(task))) = current.take() {
                    task.abort();
                    let _ = task.await;
                }
                let quiet = |state| {
                    update(&app, &h, |s| {
                        s.state = state;
                        s.listen = None;
                    })
                };
                match &w {
                    Want::Off => {
                        quiet(SmtpState::Off);
                        current = Some((w, None));
                    }
                    Want::NotManaged => {
                        quiet(SmtpState::NotManaged);
                        current = Some((w, None));
                    }
                    Want::Listen(l) => match UdpSocket::bind(l.addr).await {
                        Ok(sock) => {
                            info!("snmp: listening on {} (UDP)", l.addr);
                            let task = tokio::spawn(recv_loop(app.clone(), h.clone(), sock, live.clone()));
                            let addr = l.addr.to_string();
                            update(&app, &h, |s| {
                                s.state = SmtpState::Listening;
                                s.listen = Some(addr);
                            });
                            current = Some((w, Some(task)));
                        }
                        Err(e) => {
                            let msg = format!("{}: {e}", l.addr);
                            if !matches!(&h.status().state, SmtpState::Waiting(m) if *m == msg) {
                                warn!("snmp: cannot listen on {msg}");
                            }
                            let addr = l.addr.to_string();
                            update(&app, &h, |s| {
                                s.state = SmtpState::Waiting(msg.clone());
                                s.listen = Some(addr);
                            });
                        }
                    },
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(RECHECK) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
        if let Some((_, Some(task))) = current {
            task.abort();
        }
    });
    handle
}

async fn refuse(app: &Arc<App>, h: &SnmpHandle, peer: IpAddr, v: Verdict) {
    count(app, h, |s| {
        s.refused += 1;
        s.last_refused = Some(format!("{peer}: {}", v.describe()));
    });
    h.guard.report(app, "SNMP", peer, &v).await;
}

/// A refusal that is not worth a notification (counted, logged).
async fn refuse_text(app: &Arc<App>, h: &SnmpHandle, peer: SocketAddr, why: &str) {
    if h.guard.log_allowed("SNMP", now()).0 {
        info!("snmp: {peer}: {why}");
    }
    count(app, h, |s| {
        s.refused += 1;
        s.last_refused = Some(format!("{}: {why}", peer.ip()));
    });
}

async fn recv_loop(app: Arc<App>, h: SnmpHandle, sock: UdpSocket, live: Live) {
    let mut buf = vec![0u8; MAX_DATAGRAM];
    // Kept across restarts and rebinds (docs/security-review.zh-TW.md, 2026-12 review).
    let mut replay = app
        .secret(SECRET_REPLAY)
        .map(|b| Replay::load(&b, now()))
        .unwrap_or_default();
    let mut engine = LocalEngine::load(&app, now());
    loop {
        let (n, peer) = match sock.recv_from(&mut buf).await {
            Ok(x) => x,
            Err(_) => continue,
        };
        let policy = h.access.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let v = h.guard.check(&policy, peer.ip());
        if v != Verdict::Allowed {
            refuse(&app, &h, peer.ip(), v).await;
            continue;
        }
        let Settings {
            community,
            v3,
            min,
            answer_discovery,
        } = live.get();
        let t = now();
        // Parsing never takes the receiver down (F3): a panic drops the datagram.
        let unwind = |f: &mut dyn FnMut()| std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_ok();
        let trap = match version(&buf[..n]) {
            Some(3) => {
                let Some(u) = v3 else {
                    refuse_text(&app, &h, peer, "SNMPv3 is not enabled (no v3 user in the settings)").await;
                    continue;
                };
                // New credentials, or an administrator's reset: senders' times are learned again.
                let reset = h.reset_replay.swap(false, std::sync::atomic::Ordering::SeqCst);
                if reset {
                    replay = Replay::default();
                }
                if replay.follow(&u) || reset {
                    info!("snmp: v3 sender state starts over");
                    let _ = app.set_secret(SECRET_REPLAY, Some(&replay.save()));
                }
                // Engine-discovery probe: answered (or ignored), never warned about.
                let mut probe: Option<Option<Vec<u8>>> = None;
                {
                    let (id, boots, time, count) =
                        (engine.id.clone(), engine.boots, engine.time(t), engine.reports + 1);
                    let _ = unwind(&mut || {
                        probe = usm::parse(&buf[..n])
                            .ok()
                            .filter(usm::is_discovery)
                            .map(|m| usm::discovery_report(&m, &id, boots, time, count))
                    });
                }
                if let Some(report) = probe {
                    match (answer_discovery, report) {
                        (true, Some(r)) => {
                            engine.next_report();
                            let _ = sock.send_to(&r, peer).await;
                            info!("snmp: {peer}: answered an SNMPv3 engine discovery");
                        }
                        _ => debug!("snmp: {peer}: SNMPv3 engine discovery ignored"),
                    }
                    update(&app, &h, |s| {
                        if let Some(v) = s.v3.as_mut() {
                            v.discovery += 1;
                        }
                    });
                    continue;
                }
                let mut got = Err(Refusal::Malformed);
                let mut reply: Option<Vec<u8>> = None;
                if !unwind(&mut || got = receive_v3_as(&buf[..n], &u, &mut replay, t, Some(&mut engine), &mut reply)) {
                    warn!("snmp: a message from {peer} could not be parsed (dropped)");
                    continue;
                }
                // The Response to an Inform, or a Report with our time.
                if let Some(r) = reply.take() {
                    let _ = sock.send_to(&r, peer).await;
                    if got == Err(Refusal::NotInTimeWindow) {
                        // The sender now learns our time and sends again: not a problem.
                        info!("snmp: {peer}: told the sender our engine time");
                        continue;
                    }
                }
                match got {
                    Ok(trap) => {
                        let _ = app.set_secret(SECRET_REPLAY, Some(&replay.save()));
                        let engine = trap.engine.as_deref().map(hex);
                        update(&app, &h, |s| {
                            if let Some(v) = s.v3.as_mut() {
                                v.last_engine = engine;
                            }
                        });
                        trap
                    }
                    Err(Refusal::Malformed) => {
                        refuse_text(&app, &h, peer, Refusal::Malformed.describe()).await;
                        continue;
                    }
                    Err(r) => {
                        info!("snmp: {peer}: {}", r.describe());
                        // Which name came (printable, short): the setting can be compared.
                        let v = if r == Refusal::UnknownUser {
                            let got = usm::parse(&buf[..n])
                                .map(|m| {
                                    String::from_utf8_lossy(m.user)
                                        .chars()
                                        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
                                        .take(40)
                                        .collect::<String>()
                                })
                                .unwrap_or_default();
                            let v = Verdict::Snmpv3User {
                                got,
                                want: u.user.trim().to_string(),
                            };
                            info!("snmp: {peer}: {}", v.describe());
                            update(&app, &h, |s| {
                                s.last_refused = Some(format!("{}: {}", peer.ip(), v.describe()))
                            });
                            v
                        } else {
                            Verdict::Snmpv3(r)
                        };
                        refuse(&app, &h, peer.ip(), v).await;
                        continue;
                    }
                }
            }
            _ => {
                let mut got = Err(None);
                if !unwind(&mut || got = parse(&buf[..n])) {
                    warn!("snmp: a message from {peer} could not be parsed (dropped)");
                    continue;
                }
                let trap = match got {
                    Ok(t) => t,
                    Err(version) => {
                        let why = match version {
                            Some(v) => format!("not a trap (version {v})"),
                            None => "not an SNMP message".to_string(),
                        };
                        refuse_text(&app, &h, peer, &why).await;
                        continue;
                    }
                };
                let Some(community) = community else {
                    refuse_text(&app, &h, peer, "SNMPv1 / v2c is turned off in the settings").await;
                    continue;
                };
                if trap.community != community.as_bytes() {
                    refuse(&app, &h, peer.ip(), Verdict::WrongCommunity).await;
                    continue;
                }
                trap
            }
        };
        if trap.inform.is_some() {
            if let Some(ack) = inform_ack(&buf[..n]) {
                let _ = sock.send_to(&ack, peer).await;
            }
        }
        let note = to_notification(&trap, peer.ip(), t);
        if note.severity < min {
            count(&app, &h, |s| s.filtered += 1);
            continue;
        }
        if !h.allow(t) {
            count(&app, &h, |s| s.rate_limited += 1);
            continue;
        }
        match app.ingest(note).await {
            Ok(_) => update(&app, &h, |s| {
                s.received += 1;
                s.last_received = Some(t);
            }),
            Err(e) => warn!("snmp: storing a trap from {peer} failed: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QNAP_WARNING: [u32; 11] = [1, 3, 6, 1, 4, 1, 24681, 1, 2, 0, 2];
    const MSG_OID: [u32; 12] = [1, 3, 6, 1, 4, 1, 24681, 1, 2, 1, 0, 1];

    #[test]
    fn v2c_trap_roundtrip() {
        let b = build_v2c_trap(
            "public",
            &QNAP_WARNING,
            &[(MSG_OID.to_vec(), "[Hardware Status] Disk 3 temperature is high".into())],
            false,
        );
        let t = parse(&b).unwrap();
        assert_eq!(t.version, 1);
        assert_eq!(t.community, b"public");
        assert_eq!(t.trap_oid, QNAP_WARNING);
        assert_eq!(t.varbinds.len(), 1, "sysUpTime and snmpTrapOID are not listed");
        assert_eq!(t.inform, None);
        let n = to_notification(&t, "192.168.137.92".parse().unwrap(), 1);
        assert_eq!(n.title, "[Hardware Status] Disk 3 temperature is high");
        assert_eq!(n.severity, Severity::Warning);
        assert_eq!(n.source, Source::Snmp);
        assert!(n.body.contains("1.3.6.1.4.1.24681.1.2.1.0.1 = [Hardware Status]"));
    }

    #[test]
    fn v1_trap_and_inform_ack() {
        // SNMPv1 linkDown from 192.168.137.92, enterprise 1.3.6.1.4.1.24681, no varbinds.
        let pdu = [
            tlv(0x06, &[0x2b, 6, 1, 4, 1, 0x81, 0xc0, 0x69]),
            tlv(0x40, &[192, 168, 137, 92]),
            tlv(0x02, &[2]),
            tlv(0x02, &[0]),
            tlv(0x43, &[1]),
            tlv(0x30, &[]),
        ]
        .concat();
        let msg = [tlv(0x02, &[0]), tlv(0x04, b"public"), tlv(0xa4, &pdu)].concat();
        let t = parse(&tlv(0x30, &msg)).unwrap();
        assert_eq!((t.version, t.generic), (0, Some(2)));
        assert_eq!(t.trap_oid, vec![1, 3, 6, 1, 4, 1, 24681]);
        assert_eq!(t.agent, Some(Ipv4Addr::new(192, 168, 137, 92)));
        let n = to_notification(&t, "192.168.137.92".parse().unwrap(), 1);
        assert_eq!(
            (n.title.as_str(), n.severity),
            ("SNMP trap linkDown", Severity::Warning)
        );

        let inform = build_v2c_trap("c", &QNAP_WARNING, &[], true);
        let t = parse(&inform).unwrap();
        assert_eq!(t.inform, Some(42));
        let ack = inform_ack(&inform).unwrap();
        let mut r = Reader::new(&ack);
        let mut m = Reader::new(r.expect(0x30).unwrap());
        m.expect(0x02).unwrap();
        m.expect(0x04).unwrap();
        let mut p = Reader::new(m.expect(0xa2).unwrap());
        assert_eq!(int(p.expect(0x02).unwrap()), Some(42));
    }

    #[test]
    fn junk_and_v3() {
        assert_eq!(parse(b"hello"), Err(None));
        let v3 = tlv(0x30, &[tlv(0x02, &[3]), tlv(0x30, &[])].concat());
        assert_eq!(parse(&v3), Err(Some(3)));
        // Truncated lengths never panic.
        let b = build_v2c_trap("public", &QNAP_WARNING, &[(MSG_OID.to_vec(), "x".into())], false);
        for cut in 0..b.len() {
            let _ = parse(&b[..cut]);
        }
        assert_eq!(int_bytes(0), vec![0]);
        assert_eq!(int_bytes(128), vec![0, 128]);
        assert_eq!(int_bytes(-1), vec![0xff]);
    }

    const ENGINE: &[u8] = b"\x80\x00\x1f\x88\x80qnap-nas";

    fn v3_user(auth: AuthProtocol, privacy: PrivProtocol) -> V3User {
        V3User {
            user: "qnap".into(),
            auth,
            privacy,
            auth_ku: usm::password_to_key(auth, b"authpass1"),
            priv_ku: usm::password_to_key(auth, b"privpass1"),
        }
    }

    fn v3_trap(auth: AuthProtocol, privacy: PrivProtocol, apw: &str, ppw: &str, time: u32, text: &str) -> Vec<u8> {
        v3_trap_at(auth, privacy, apw, ppw, 1, time, text)
    }

    fn v3_trap_at(
        auth: AuthProtocol,
        privacy: PrivProtocol,
        apw: &str,
        ppw: &str,
        boots: u32,
        time: u32,
        text: &str,
    ) -> Vec<u8> {
        let pdu = nlm_core::snmp::trap_pdu(&QNAP_WARNING, &[(MSG_OID.to_vec(), text.into())], false);
        let c = usm::Credentials {
            user: "qnap",
            auth,
            auth_password: apw,
            privacy,
            priv_password: ppw,
        };
        let salt = (time as u64 * 7919 + boots as u64).to_be_bytes();
        usm::build_trap(&c, ENGINE, boots, time, salt, &pdu)
    }

    /// RFC 3414 §4 discovery, then an Inform to us as the authoritative engine (as net-snmp
    /// on a QNAP does): answered with a Report, then accepted and acknowledged; a wrong time
    /// gets an authenticated Report with ours.
    #[test]
    fn v3_discovery_and_inform() {
        use AuthProtocol::Md5;
        use PrivProtocol::Des;
        let now = 2_000_000;
        let mut engine = LocalEngine::new(vec![0x80, 0, 0x1f, 0x88, 5, 1, 2, 3, 4, 5, 6, 7, 8], 3, now - 100);
        let user = v3_user(Md5, Des);
        // The probe: no user, no engine, reportable, an empty GetRequest.
        let get = tlv(
            0xa0,
            &[
                tlv(0x02, &[0x30, 0x39]),
                tlv(0x02, &[0]),
                tlv(0x02, &[0]),
                tlv(0x30, &[]),
            ]
            .concat(),
        );
        let probe = usm::build_message(None, b"", 4242, usm::FLAG_REPORTABLE, b"", 0, 0, [0; 8], &get);
        let m = usm::parse(&probe).unwrap();
        assert!(usm::is_discovery(&m));
        let report = usm::discovery_report(&m, &engine.id, engine.boots, engine.time(now), 1).unwrap();
        let r = usm::parse(&report).unwrap();
        assert_eq!(
            (r.msg_id, r.engine_id, r.boots, r.time, r.flags),
            (4242, &engine.id[..], 3, 100, 0)
        );
        let (tag, body) = usm::scoped_pdu(r.data).unwrap();
        assert_eq!(tag, 0xa8);
        assert!(body.windows(10).any(|w| w == [0x2b, 6, 1, 6, 3, 15, 1, 1, 4, 0]));
        assert_eq!(usm::scoped_request_id(r.data).as_deref(), Some(&[0x30, 0x39][..]));
        // The Inform, with our engine ID and time, authenticated and encrypted.
        let keys = Keys::localized(Md5, &user.auth_ku, Des, &user.priv_ku, &engine.id);
        let inform_pdu = nlm_core::snmp::trap_pdu(&QNAP_WARNING, &[(MSG_OID.to_vec(), "Disk 2 hot".into())], true);
        let flags = usm::FLAG_AUTH | usm::FLAG_PRIV | usm::FLAG_REPORTABLE;
        let eid = engine.id.clone();
        let inform = |time: u32, id: i64| {
            usm::build_message(Some(&keys), b"qnap", id, flags, &eid, 3, time, [9; 8], &inform_pdu)
        };
        let mut replay = Replay::default();
        let mut reply = None;
        let t = receive_v3_as(
            &inform(101, 7),
            &user,
            &mut replay,
            now + 1,
            Some(&mut engine),
            &mut reply,
        )
        .unwrap();
        assert!(t.authenticated && t.encrypted);
        let resp = reply.take().expect("a Response");
        let rm = usm::parse(&resp).unwrap();
        assert_eq!((rm.msg_id, rm.engine_id, rm.flags & 3), (7, &engine.id[..], 3));
        assert!(rm.authentic(&resp, &keys));
        let plain = rm.scoped_pdu(Some(&keys)).unwrap();
        assert_eq!(usm::scoped_pdu(&plain).unwrap().0, 0xa2);
        // Far from our time: refused, and the sender is told our time (authenticated).
        let late = receive_v3_as(
            &inform(5000, 8),
            &user,
            &mut replay,
            now + 2,
            Some(&mut engine),
            &mut reply,
        );
        assert_eq!(late.err(), Some(Refusal::NotInTimeWindow));
        let rep = reply.take().expect("a Report");
        let rr = usm::parse(&rep).unwrap();
        assert!(rr.authentic(&rep, &keys));
        assert_eq!((rr.boots, rr.time), (3, 102));
        // An Inform to another engine is still refused.
        let mut other = LocalEngine::new(vec![0x80, 9, 9, 9, 9], 1, now);
        let r = receive_v3_as(
            &inform(101, 9),
            &user,
            &mut Replay::default(),
            now,
            Some(&mut other),
            &mut reply,
        );
        assert!(r.is_err());
    }

    /// The replay state survives a restart of the receiver (service restart, rebind): a
    /// captured trap is refused afterwards, as an exact replay and when it is out of date.
    #[test]
    fn v3_replay_state_survives_a_restart() {
        use AuthProtocol::*;
        use PrivProtocol::Des;
        let now = 1_000_000;
        let user = v3_user(Md5, Des);
        let mut r = Replay::default();
        let captured = v3_trap(Md5, Des, "authpass1", "privpass1", 500, "Disk 2 failed");
        assert!(receive_v3(&captured, &user, &mut r, now).is_ok());
        let later = v3_trap(Md5, Des, "authpass1", "privpass1", 900, "x");
        assert!(receive_v3(&later, &user, &mut r, now + 400).is_ok());
        let saved = r.save();

        // Restart: the exact datagram again, shortly after.
        let mut fresh = Replay::load(&saved, now + 410);
        assert_eq!(
            receive_v3(&later, &user, &mut fresh, now + 410).err(),
            Some(Refusal::Replayed)
        );
        // An old capture (engine time 500, now ~910) is out of the window.
        let mut fresh = Replay::load(&saved, now + 410);
        assert_eq!(
            receive_v3(&captured, &user, &mut fresh, now + 410).err(),
            Some(Refusal::NotInTimeWindow)
        );
        // Damaged state is ignored (as before: nothing known).
        assert!(Replay::load(b"\xff not json", now).engines.is_empty());
    }

    /// A NAS whose engine boots went back (reset, firmware update) would be refused for good
    /// now that the state survives a restart: changing the v3 user or its passwords starts
    /// over, and so does an administrator's reset.
    #[test]
    fn v3_state_starts_over_for_new_credentials() {
        use AuthProtocol::*;
        use PrivProtocol::Des;
        let now = 1_000_000;
        let user = v3_user(Md5, Des);
        let mut r = Replay::default();
        assert!(r.follow(&user), "first use takes the user");
        let t = v3_trap(Md5, Des, "authpass1", "privpass1", 900, "x");
        assert!(receive_v3(&t, &user, &mut r, now).is_ok());
        let mut kept = Replay::load(&r.save(), now + 1);
        assert!(!kept.follow(&user), "same user: state kept");
        assert!(!kept.engines.is_empty());
        let mut other = user.clone();
        other.auth_ku[0] ^= 1;
        assert!(kept.follow(&other), "a new password starts over");
        assert!(kept.engines.is_empty() && kept.seen.is_empty());
    }

    #[test]
    fn v3_checks() {
        use AuthProtocol::*;
        use PrivProtocol::{Aes, Des};
        let now = 1_000_000;
        let md5des = v3_user(Md5, Des);
        let mut r = Replay::default();
        let ok = v3_trap(Md5, Des, "authpass1", "privpass1", 500, "Disk 2 failed");
        let t = receive_v3(&ok, &md5des, &mut r, now).unwrap();
        assert_eq!((t.version, t.authenticated, t.encrypted), (3, true, true));
        assert_eq!(t.engine.as_deref(), Some(ENGINE));
        let n = to_notification(&t, "192.168.137.92".parse().unwrap(), now);
        assert_eq!(n.title, "Disk 2 failed");
        assert!(n.tags.contains(&"v3".to_string()));
        // Exact replay.
        assert_eq!(receive_v3(&ok, &md5des, &mut r, now + 1).err(), Some(Refusal::Replayed));
        // Later messages are fine; one from long before is not.
        let later = v3_trap(Md5, Des, "authpass1", "privpass1", 520, "x");
        assert!(receive_v3(&later, &md5des, &mut r, now + 20).is_ok());
        let old = v3_trap(Md5, Des, "authpass1", "privpass1", 100, "x");
        assert_eq!(
            receive_v3(&old, &md5des, &mut r, now + 20).err(),
            Some(Refusal::NotInTimeWindow)
        );
        // A restarted agent (boots + 1, time from 0) is accepted; going back in boots is not.
        let reboot = v3_trap_at(Md5, Des, "authpass1", "privpass1", 2, 3, "x");
        assert!(receive_v3(&reboot, &md5des, &mut r, now + 30).is_ok());
        assert_eq!(
            receive_v3(&later, &md5des, &mut r, now + 30).err(),
            Some(Refusal::NotInTimeWindow)
        );

        // Wrong passwords, protocols, user, level.
        let mut r = Replay::default();
        let wrong_auth = v3_trap(Md5, Des, "authpassX", "privpass1", 5, "x");
        assert_eq!(
            receive_v3(&wrong_auth, &md5des, &mut r, now).err(),
            Some(Refusal::WrongDigest)
        );
        let sha = v3_trap(Sha, Des, "authpass1", "privpass1", 5, "x");
        assert_eq!(receive_v3(&sha, &md5des, &mut r, now).err(), Some(Refusal::WrongDigest));
        let wrong_priv = v3_trap(Md5, Des, "authpass1", "privpassX", 6, "x");
        assert_eq!(
            receive_v3(&wrong_priv, &md5des, &mut r, now).err(),
            Some(Refusal::Decryption)
        );
        let aes = v3_trap(Md5, Aes, "authpass1", "privpass1", 7, "x");
        assert_eq!(receive_v3(&aes, &md5des, &mut r, now).err(), Some(Refusal::Decryption));
        let plain = v3_trap(Md5, PrivProtocol::None, "authpass1", "", 8, "x");
        assert_eq!(receive_v3(&plain, &md5des, &mut r, now).err(), Some(Refusal::Level));
        let noauth = v3_trap(AuthProtocol::None, PrivProtocol::None, "", "", 8, "x");
        assert_eq!(receive_v3(&noauth, &md5des, &mut r, now).err(), Some(Refusal::Level));
        let auth_only = v3_user(Md5, PrivProtocol::None);
        assert!(receive_v3(&plain, &auth_only, &mut r, now).is_ok());
        assert_eq!(
            receive_v3(&ok, &auth_only, &mut r, now).err(),
            Some(Refusal::UnsupportedLevel)
        );
        let mut other = v3_user(Md5, Des);
        other.user = "admin".into();
        assert_eq!(receive_v3(&ok, &other, &mut r, now).err(), Some(Refusal::UnknownUser));
        let mut nokey = v3_user(Md5, Des);
        nokey.priv_ku.clear();
        assert_eq!(receive_v3(&ok, &nokey, &mut r, now).err(), Some(Refusal::NoKey));
        // Tampering with any byte is caught.
        for i in (0..ok.len()).step_by(7) {
            let mut t = ok.clone();
            t[i] ^= 0x10;
            assert!(
                receive_v3(&t, &md5des, &mut Replay::default(), now).is_err(),
                "byte {i}"
            );
        }
    }

    #[tokio::test]
    async fn received_over_udp() {
        use nlm_ipc::{Request, Response};
        let dir = std::env::temp_dir().join(format!("nlm-snmp-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let h = SnmpHandle::default();
        let mut c = AppConfig::default();
        c.senders.allow_local = true;
        *h.access.lock().unwrap() = Access::from_config(&c);
        let user = v3_user(AuthProtocol::Sha, PrivProtocol::Aes);
        let live = Live::new(Settings {
            community: Some("s3cret".into()),
            v3: Some(Arc::new(user)),
            min: Severity::Warning,
            answer_discovery: true,
        });
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let task = tokio::spawn(recv_loop(app.clone(), h.clone(), sock, live));
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let text = (MSG_OID.to_vec(), "Volume degraded".to_string());
        client
            .send_to(
                &build_v2c_trap("wrong", &QNAP_WARNING, std::slice::from_ref(&text), false),
                addr,
            )
            .await
            .unwrap();
        client
            .send_to(&build_v2c_trap("s3cret", &QNAP_WARNING, &[text], true), addr)
            .await
            .unwrap();
        // The inform is acknowledged.
        let mut ack = [0u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(2), client.recv(&mut ack))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0 && ack[..n].contains(&0xa2));
        // SNMPv3 engine discovery: answered with our engine ID, no refusal recorded.
        let refused_before = h.status.lock().unwrap().refused;
        let get = tlv(
            0xa0,
            &[tlv(0x02, &[7]), tlv(0x02, &[0]), tlv(0x02, &[0]), tlv(0x30, &[])].concat(),
        );
        let probe = usm::build_message(None, b"", 99, usm::FLAG_REPORTABLE, b"", 0, 0, [0; 8], &get);
        client.send_to(&probe, addr).await.unwrap();
        let n = tokio::time::timeout(Duration::from_secs(2), client.recv(&mut ack))
            .await
            .unwrap()
            .unwrap();
        let rep = usm::parse(&ack[..n]).unwrap();
        assert!(rep.engine_id.len() >= 5 && rep.msg_id == 99);
        assert_eq!(h.status.lock().unwrap().refused, refused_before, "not a refusal");
        // SNMPv3: an encrypted trap, then the same datagram again (replay).
        let v3 = v3_trap(
            AuthProtocol::Sha,
            PrivProtocol::Aes,
            "authpass1",
            "privpass1",
            10,
            "Fan stopped",
        );
        client.send_to(&v3, addr).await.unwrap();
        client.send_to(&v3, addr).await.unwrap();
        for _ in 0..100 {
            if h.status().received == 2 && h.status().refused == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let st = h.status();
        assert_eq!((st.received, st.refused), (2, 2), "{st:?}");
        assert!(st.last_refused.as_deref().unwrap_or("").contains("重送"), "{st:?}");
        let Response::Notifications(list) = app.handle(Request::List(Default::default()), false).await else {
            panic!()
        };
        assert!(list.iter().any(|n| n.title == "Volume degraded"));
        let fan = list.iter().find(|n| n.title == "Fan stopped").unwrap();
        assert!(fan.tags.iter().any(|t| t == "encrypted"), "{:?}", fan.tags);
        task.abort();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
