//! SNMPv3 messages with the user-based security model (RFC 3412 / 3414 / 3826):
//! HMAC-MD5-96 and HMAC-SHA-96 authentication, CBC-DES and CFB-AES-128 privacy.
//!
//! The receiver of a trap is not the authoritative engine: the sender is. Keys are localized
//! with the sender's engine ID, which arrives in every message, so one password covers any
//! number of NAS units. Shared by the service (receiving) and `nlm-cli snmp send-test`.

use crate::snmp::{int, int_bytes, tlv, Reader};
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use sha1::Sha1;

pub const FLAG_AUTH: u8 = 0x01;
pub const FLAG_PRIV: u8 = 0x02;
pub const FLAG_REPORTABLE: u8 = 0x04;
/// User-based security model.
const USM: i64 = 3;
/// RFC 3414 §11.2: passwords shorter than this are refused.
pub const MIN_PASSWORD: usize = 8;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthProtocol {
    #[default]
    None,
    /// HMAC-MD5-96.
    Md5,
    /// HMAC-SHA-96.
    Sha,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivProtocol {
    #[default]
    None,
    /// CBC-DES (RFC 3414 §8).
    Des,
    /// CFB128-AES-128 (RFC 3826).
    Aes,
}

impl AuthProtocol {
    pub fn label(self) -> &'static str {
        match self {
            AuthProtocol::None => "none",
            AuthProtocol::Md5 => "HMAC-MD5",
            AuthProtocol::Sha => "HMAC-SHA",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "md5" => Some(Self::Md5),
            "sha" | "sha1" => Some(Self::Sha),
            _ => None,
        }
    }
}

impl PrivProtocol {
    pub fn label(self) -> &'static str {
        match self {
            PrivProtocol::None => "none",
            PrivProtocol::Des => "CBC-DES",
            PrivProtocol::Aes => "CFB-AES-128",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "des" => Some(Self::Des),
            "aes" | "aes128" => Some(Self::Aes),
            _ => None,
        }
    }
}

fn hash(p: AuthProtocol, parts: &[&[u8]]) -> Vec<u8> {
    match p {
        AuthProtocol::Sha => {
            let mut h = Sha1::new();
            parts.iter().for_each(|x| h.update(x));
            h.finalize().to_vec()
        }
        _ => {
            let mut h = Md5::new();
            parts.iter().for_each(|x| h.update(x));
            h.finalize().to_vec()
        }
    }
}

/// Ku: the password repeated to 1 MB, hashed (RFC 3414 A.2). Slow on purpose; cache it.
pub fn password_to_key(p: AuthProtocol, password: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let mut buf = [0u8; 64];
    let mut idx = 0;
    let mut feed = |h: &mut dyn FnMut(&[u8])| {
        for _ in 0..(1_048_576 / 64) {
            for b in buf.iter_mut() {
                *b = password[idx % password.len()];
                idx += 1;
            }
            h(&buf);
        }
    };
    match p {
        AuthProtocol::Sha => {
            let mut h = Sha1::new();
            feed(&mut |b| h.update(b));
            h.finalize().to_vec()
        }
        _ => {
            let mut h = Md5::new();
            feed(&mut |b| h.update(b));
            h.finalize().to_vec()
        }
    }
}

/// Kul = H(Ku || engineID || Ku).
pub fn localize(p: AuthProtocol, ku: &[u8], engine_id: &[u8]) -> Vec<u8> {
    hash(p, &[ku, engine_id, ku])
}

/// The first 12 bytes of HMAC over the whole message.
pub fn hmac96(p: AuthProtocol, key: &[u8], msg: &[u8]) -> [u8; 12] {
    let full = match p {
        AuthProtocol::Sha => {
            let mut m = <Hmac<Sha1> as Mac>::new_from_slice(key).expect("any key length");
            m.update(msg);
            m.finalize().into_bytes().to_vec()
        }
        _ => {
            let mut m = <Hmac<Md5> as Mac>::new_from_slice(key).expect("any key length");
            m.update(msg);
            m.finalize().into_bytes().to_vec()
        }
    };
    let mut out = [0u8; 12];
    out.copy_from_slice(&full[..12]);
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Localized keys for one sender engine.
#[derive(Clone, PartialEq, Eq)]
pub struct Keys {
    pub auth: AuthProtocol,
    pub auth_key: Vec<u8>,
    pub privacy: PrivProtocol,
    /// Localized with the authentication protocol's hash (RFC 3414 §8.1.1.1, RFC 3826 §3.1.2.1).
    pub priv_key: Vec<u8>,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Keys({:?}, {:?})", self.auth, self.privacy)
    }
}

impl Keys {
    /// From the cached Ku of each password.
    pub fn localized(
        auth: AuthProtocol,
        auth_ku: &[u8],
        privacy: PrivProtocol,
        priv_ku: &[u8],
        engine_id: &[u8],
    ) -> Self {
        let auth_key = if auth == AuthProtocol::None {
            Vec::new()
        } else {
            localize(auth, auth_ku, engine_id)
        };
        let priv_key = if privacy == PrivProtocol::None || auth == AuthProtocol::None {
            Vec::new()
        } else {
            localize(auth, priv_ku, engine_id)
        };
        Self {
            auth,
            auth_key,
            privacy,
            priv_key,
        }
    }
}

fn des_cipher(key: &[u8]) -> des::Des {
    des::Des::new_from_slice(&key[..8]).expect("8-byte key")
}

/// Decrypts msgData. None: wrong sizes (wrong key material shows up later, as bad BER).
pub fn decrypt(p: PrivProtocol, key: &[u8], boots: u32, time: u32, salt: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if salt.len() != 8 {
        return None;
    }
    match p {
        PrivProtocol::None => Some(data.to_vec()),
        PrivProtocol::Des => {
            if key.len() < 16 || data.is_empty() || !data.len().is_multiple_of(8) {
                return None;
            }
            let c = des_cipher(key);
            let mut prev: [u8; 8] = std::array::from_fn(|i| key[8 + i] ^ salt[i]);
            let mut out = Vec::with_capacity(data.len());
            for chunk in data.chunks(8) {
                let mut block = des::cipher::generic_array::GenericArray::clone_from_slice(chunk);
                c.decrypt_block(&mut block);
                out.extend(block.iter().zip(prev).map(|(b, v)| b ^ v));
                prev.copy_from_slice(chunk);
            }
            Some(out)
        }
        PrivProtocol::Aes => {
            if key.len() < 16 {
                return None;
            }
            Some(aes_cfb(key, boots, time, salt, data, false))
        }
    }
}

/// Encrypts a scoped PDU (DES pads with zeros to whole blocks).
pub fn encrypt(p: PrivProtocol, key: &[u8], boots: u32, time: u32, salt: &[u8; 8], data: &[u8]) -> Vec<u8> {
    match p {
        PrivProtocol::None => data.to_vec(),
        PrivProtocol::Des => {
            let c = des_cipher(key);
            let mut prev: [u8; 8] = std::array::from_fn(|i| key[8 + i] ^ salt[i]);
            let mut padded = data.to_vec();
            padded.resize(data.len().div_ceil(8) * 8, 0);
            let mut out = Vec::with_capacity(padded.len());
            for chunk in padded.chunks(8) {
                let x: [u8; 8] = std::array::from_fn(|i| chunk[i] ^ prev[i]);
                let mut block = des::cipher::generic_array::GenericArray::from(x);
                c.encrypt_block(&mut block);
                prev.copy_from_slice(&block);
                out.extend_from_slice(&block);
            }
            out
        }
        PrivProtocol::Aes => aes_cfb(key, boots, time, salt, data, true),
    }
}

fn aes_cfb(key: &[u8], boots: u32, time: u32, salt: &[u8], data: &[u8], encrypting: bool) -> Vec<u8> {
    let c = aes::Aes128::new_from_slice(&key[..16]).expect("16-byte key");
    let mut iv = [0u8; 16];
    iv[..4].copy_from_slice(&boots.to_be_bytes());
    iv[4..8].copy_from_slice(&time.to_be_bytes());
    iv[8..].copy_from_slice(salt);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut ks = aes::cipher::generic_array::GenericArray::from(iv);
        c.encrypt_block(&mut ks);
        let o: Vec<u8> = chunk.iter().zip(ks.iter()).map(|(a, b)| a ^ b).collect();
        let cipher = if encrypting { &o[..] } else { chunk };
        iv = [0u8; 16];
        iv[..cipher.len()].copy_from_slice(cipher);
        out.extend(o);
    }
    out
}

/// The parts of an SNMPv3 message; slices borrow the received datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message<'a> {
    pub msg_id: i64,
    pub flags: u8,
    pub engine_id: &'a [u8],
    pub boots: u32,
    pub time: u32,
    pub user: &'a [u8],
    pub auth_params: &'a [u8],
    /// Where `auth_params` starts in the datagram (zeroed for the HMAC).
    pub auth_offset: usize,
    pub priv_params: &'a [u8],
    /// The ScopedPDU (a whole SEQUENCE) or, with privacy, the encrypted one.
    pub data: &'a [u8],
}

/// Why a v3 message was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Malformed,
    /// Not the user-based security model.
    SecurityModel,
    UnknownUser,
    /// Weaker than configured (e.g. no authentication while a password is set).
    Level,
    /// Authentication configured but no password stored.
    NoKey,
    WrongDigest,
    /// Old boots / time: a replayed or delayed message.
    NotInTimeWindow,
    /// Same digest seen before.
    Replayed,
    Decryption,
    /// Encrypted, but the receiver has no privacy configured.
    UnsupportedLevel,
    /// v3 Inform: needs this receiver as authoritative engine (discovery), not supported.
    Inform,
}

impl Refusal {
    pub fn describe(self) -> &'static str {
        match self {
            Refusal::Malformed => "malformed SNMPv3 message",
            Refusal::SecurityModel => "SNMPv3: not the user-based security model",
            Refusal::UnknownUser => "SNMPv3: unknown user name",
            Refusal::Level => "SNMPv3: security level lower than configured",
            Refusal::NoKey => "SNMPv3: no password stored",
            Refusal::WrongDigest => "SNMPv3: wrong authentication (password / protocol)",
            Refusal::NotInTimeWindow => "SNMPv3: not in time window (replayed or old)",
            Refusal::Replayed => "SNMPv3: replayed message",
            Refusal::Decryption => "SNMPv3: decryption failed (privacy password / protocol)",
            Refusal::UnsupportedLevel => "SNMPv3: encrypted, but privacy is not configured",
            Refusal::Inform => "SNMPv3 inform is not supported; use traps",
        }
    }
}

fn u31(b: &[u8]) -> Option<u32> {
    int(b).filter(|v| (0..=i32::MAX as i64).contains(v)).map(|v| v as u32)
}

fn offset(outer: &[u8], inner: &[u8]) -> usize {
    inner.as_ptr() as usize - outer.as_ptr() as usize
}

/// Splits an SNMPv3 message (version 3 already seen or not).
pub fn parse(b: &[u8]) -> Result<Message<'_>, Refusal> {
    let mut top = Reader::new(b);
    let msg = top.expect(0x30).ok_or(Refusal::Malformed)?;
    let mut r = Reader::new(msg);
    if r.expect(0x02).and_then(int) != Some(3) {
        return Err(Refusal::Malformed);
    }
    let global = r.expect(0x30).ok_or(Refusal::Malformed)?;
    let mut g = Reader::new(global);
    let msg_id = g.expect(0x02).and_then(int).ok_or(Refusal::Malformed)?;
    let _max = g.expect(0x02).and_then(int).ok_or(Refusal::Malformed)?;
    let flags = match g.expect(0x04) {
        Some([f]) => *f,
        _ => return Err(Refusal::Malformed),
    };
    if flags & FLAG_PRIV != 0 && flags & FLAG_AUTH == 0 {
        return Err(Refusal::Malformed);
    }
    if g.expect(0x02).and_then(int) != Some(USM) {
        return Err(Refusal::SecurityModel);
    }
    let sec = r.expect(0x04).ok_or(Refusal::Malformed)?;
    let mut s = Reader::new(sec);
    let sp = s.expect(0x30).ok_or(Refusal::Malformed)?;
    let mut s = Reader::new(sp);
    let engine_id = s.expect(0x04).filter(|e| e.len() <= 32).ok_or(Refusal::Malformed)?;
    let boots = s.expect(0x02).and_then(u31).ok_or(Refusal::Malformed)?;
    let time = s.expect(0x02).and_then(u31).ok_or(Refusal::Malformed)?;
    let user = s.expect(0x04).filter(|u| u.len() <= 32).ok_or(Refusal::Malformed)?;
    let auth_params = s.expect(0x04).ok_or(Refusal::Malformed)?;
    let priv_params = s.expect(0x04).ok_or(Refusal::Malformed)?;
    let (tag, body) = r.tlv().ok_or(Refusal::Malformed)?;
    let data = match (tag, flags & FLAG_PRIV != 0) {
        (0x04, true) => body,
        // The whole ScopedPDU SEQUENCE, tag and length included.
        (0x30, false) => whole_tlv(b, body).ok_or(Refusal::Malformed)?,
        _ => return Err(Refusal::Malformed),
    };
    Ok(Message {
        msg_id,
        flags,
        engine_id,
        boots,
        time,
        user,
        auth_params,
        auth_offset: offset(b, auth_params),
        priv_params,
        data,
    })
}

/// The complete TLV (header included) whose contents are `body`, inside `b`.
fn whole_tlv<'a>(b: &'a [u8], body: &[u8]) -> Option<&'a [u8]> {
    let end = offset(b, body) + body.len();
    // Header: tag + 1..5 length bytes; find the start whose TLV ends exactly at `end`.
    let start = offset(b, body);
    (2..=6).filter_map(|h| start.checked_sub(h)).find_map(|s| {
        let mut r = Reader::new(&b[s..end]);
        match r.tlv() {
            Some((0x30, x)) if x.as_ptr() == body.as_ptr() && r.done() => Some(&b[s..end]),
            _ => None,
        }
    })
}

impl Message<'_> {
    pub fn level(&self) -> (bool, bool) {
        (self.flags & FLAG_AUTH != 0, self.flags & FLAG_PRIV != 0)
    }

    /// Checks the digest with localized keys.
    pub fn authentic(&self, datagram: &[u8], keys: &Keys) -> bool {
        if self.auth_params.len() != 12 || keys.auth_key.is_empty() {
            return false;
        }
        let mut copy = datagram.to_vec();
        copy[self.auth_offset..self.auth_offset + 12].fill(0);
        ct_eq(&hmac96(keys.auth, &keys.auth_key, &copy), self.auth_params)
    }

    /// The plaintext ScopedPDU SEQUENCE (DES may leave zero padding after it).
    pub fn scoped_pdu(&self, keys: Option<&Keys>) -> Result<Vec<u8>, Refusal> {
        if self.flags & FLAG_PRIV == 0 {
            return Ok(self.data.to_vec());
        }
        let k = keys.filter(|k| k.privacy != PrivProtocol::None && !k.priv_key.is_empty());
        let k = k.ok_or(Refusal::UnsupportedLevel)?;
        decrypt(
            k.privacy,
            &k.priv_key,
            self.boots,
            self.time,
            self.priv_params,
            self.data,
        )
        .ok_or(Refusal::Decryption)
    }
}

/// The PDU (tag, contents) of a ScopedPDU SEQUENCE.
pub fn scoped_pdu(b: &[u8]) -> Option<(u8, &[u8])> {
    let seq = Reader::new(b).expect(0x30)?;
    // Only zero padding may follow (DES).
    if !b[consumed(b)..].iter().all(|x| *x == 0) {
        return None;
    }
    let mut r = Reader::new(seq);
    let _context_engine = r.expect(0x04)?;
    let _context_name = r.expect(0x04)?;
    let pdu = r.tlv()?;
    r.done().then_some(pdu)
}

fn consumed(b: &[u8]) -> usize {
    let mut r = Reader::new(b);
    match r.tlv() {
        Some((_, body)) => offset(b, body) + body.len(),
        None => b.len(),
    }
}

/// What a sender uses: user, protocols, passwords.
pub struct Credentials<'a> {
    pub user: &'a str,
    pub auth: AuthProtocol,
    pub auth_password: &'a str,
    pub privacy: PrivProtocol,
    pub priv_password: &'a str,
}

/// An SNMPv3 Trap (as authoritative engine `engine_id`), authenticated and encrypted as the
/// credentials say. `salt` is the privacy salt (unique per message).
pub fn build_trap(c: &Credentials, engine_id: &[u8], boots: u32, time: u32, salt: [u8; 8], pdu: &[u8]) -> Vec<u8> {
    let auth_ku = password_to_key(c.auth, c.auth_password.as_bytes());
    let priv_ku = password_to_key(c.auth, c.priv_password.as_bytes());
    let keys = Keys::localized(c.auth, &auth_ku, c.privacy, &priv_ku, engine_id);
    let auth = c.auth != AuthProtocol::None;
    let privacy = auth && c.privacy != PrivProtocol::None;
    let flags = ((auth as u8) * FLAG_AUTH) | ((privacy as u8) * FLAG_PRIV);
    build_message(
        Some(&keys),
        c.user.as_bytes(),
        time as i64 ^ 0x1234,
        flags,
        engine_id,
        boots,
        time,
        salt,
        pdu,
    )
}

/// One SNMPv3 message: security parameters of `engine_id` (`boots`, `time`), from `user`,
/// at the level in `flags` (FLAG_AUTH / FLAG_PRIV, plus FLAG_REPORTABLE); `keys` are
/// localized to `engine_id` (needed with FLAG_AUTH). `pdu` is a whole PDU TLV.
#[allow(clippy::too_many_arguments)]
pub fn build_message(
    keys: Option<&Keys>,
    user: &[u8],
    msg_id: i64,
    flags: u8,
    engine_id: &[u8],
    boots: u32,
    time: u32,
    salt: [u8; 8],
    pdu: &[u8],
) -> Vec<u8> {
    let auth = flags & FLAG_AUTH != 0 && keys.is_some_and(|k| !k.auth_key.is_empty());
    let privacy = auth && flags & FLAG_PRIV != 0 && keys.is_some_and(|k| !k.priv_key.is_empty());
    let flags = (flags & FLAG_REPORTABLE) | ((auth as u8) * FLAG_AUTH) | ((privacy as u8) * FLAG_PRIV);
    let mut scoped = tlv(0x04, engine_id);
    scoped.extend(tlv(0x04, b""));
    scoped.extend_from_slice(pdu);
    let scoped = tlv(0x30, &scoped);
    let (data, priv_params) = match keys {
        Some(k) if privacy => {
            let salt = if k.privacy == PrivProtocol::Des {
                let mut s = salt;
                s[..4].copy_from_slice(&boots.to_be_bytes());
                s
            } else {
                salt
            };
            (
                tlv(0x04, &encrypt(k.privacy, &k.priv_key, boots, time, &salt, &scoped)),
                salt.to_vec(),
            )
        }
        _ => (scoped, Vec::new()),
    };
    let mut global = tlv(0x02, &int_bytes(msg_id));
    global.extend(tlv(0x02, &int_bytes(65507)));
    global.extend(tlv(0x04, &[flags]));
    global.extend(tlv(0x02, &int_bytes(USM)));
    let mut sp = tlv(0x04, engine_id);
    sp.extend(tlv(0x02, &int_bytes(boots as i64)));
    sp.extend(tlv(0x02, &int_bytes(time as i64)));
    sp.extend(tlv(0x04, user));
    sp.extend(tlv(0x04, if auth { &[0u8; 12][..] } else { &[] }));
    sp.extend(tlv(0x04, &priv_params));
    let mut m = tlv(0x02, &[3]);
    m.extend(tlv(0x30, &global));
    m.extend(tlv(0x04, &tlv(0x30, &sp)));
    m.extend(data);
    let mut out = tlv(0x30, &m);
    if let (true, Some(k)) = (auth, keys) {
        let at = parse(&out).expect("own message").auth_offset;
        let d = hmac96(k.auth, &k.auth_key, &out);
        out[at..at + 12].copy_from_slice(&d);
    }
    out
}

/// usmStatsUnknownEngineIDs.0 (RFC 3414 §5).
const OID_UNKNOWN_ENGINE_IDS: [u8; 10] = [0x2b, 6, 1, 6, 3, 15, 1, 1, 4, 0];
/// usmStatsNotInTimeWindows.0.
const OID_NOT_IN_TIME_WINDOWS: [u8; 10] = [0x2b, 6, 1, 6, 3, 15, 1, 1, 2, 0];

/// An engine-ID discovery probe (RFC 3414 §4): no user, no authentication, reportable.
/// Senders of Informs (and some of Traps) send one first and wait for the Report.
pub fn is_discovery(m: &Message) -> bool {
    m.user.is_empty() && m.flags & FLAG_AUTH == 0 && m.flags & FLAG_REPORTABLE != 0
}

/// The request-id of a PDU's contents (raw INTEGER contents).
fn request_id(pdu: &[u8]) -> Option<&[u8]> {
    Reader::new(pdu).expect(0x02)
}

fn report_pdu(request_id: &[u8], oid: &[u8], count: u32) -> Vec<u8> {
    let mut vb = tlv(0x06, oid);
    vb.extend(tlv(0x41, &int_bytes(count as i64)));
    let mut body = tlv(0x02, request_id);
    body.extend(tlv(0x02, &int_bytes(0)));
    body.extend(tlv(0x02, &int_bytes(0)));
    body.extend(tlv(0x30, &tlv(0x30, &vb)));
    tlv(0xa8, &body)
}

/// The Report answering a discovery probe: this engine's ID, boots and time (RFC 3414
/// §3.2 step 3b), unauthenticated. None when the probe has no readable PDU.
pub fn discovery_report(m: &Message, engine_id: &[u8], boots: u32, time: u32, count: u32) -> Option<Vec<u8>> {
    if m.flags & FLAG_PRIV != 0 {
        return None;
    }
    let (_, pdu) = scoped_pdu(m.data)?;
    let report = report_pdu(request_id(pdu)?, &OID_UNKNOWN_ENGINE_IDS, count);
    Some(build_message(
        None, b"", m.msg_id, 0, engine_id, boots, time, [0; 8], &report,
    ))
}

/// The authenticated Report telling a sender our boots and time (RFC 3414 §3.2 step 7):
/// it then sends again inside the time window.
#[allow(clippy::too_many_arguments)]
pub fn time_window_report(
    m: &Message,
    keys: &Keys,
    request: &[u8],
    engine_id: &[u8],
    boots: u32,
    time: u32,
    count: u32,
) -> Option<Vec<u8>> {
    let report = report_pdu(request, &OID_NOT_IN_TIME_WINDOWS, count);
    Some(build_message(
        Some(keys),
        m.user,
        m.msg_id,
        FLAG_AUTH,
        engine_id,
        boots,
        time,
        [0; 8],
        &report,
    ))
}

/// The Response acknowledging an Inform (RFC 3416 §4.2.7: same request-id and varbinds),
/// at the Inform's security level, as authoritative engine `engine_id`.
#[allow(clippy::too_many_arguments)]
pub fn inform_response(
    m: &Message,
    keys: Option<&Keys>,
    pdu: &[u8],
    engine_id: &[u8],
    boots: u32,
    time: u32,
    salt: [u8; 8],
) -> Option<Vec<u8>> {
    let mut p = Reader::new(pdu);
    let req = p.expect(0x02)?;
    p.tlv()?;
    p.tlv()?;
    let vbs = p.expect(0x30)?;
    let mut body = tlv(0x02, req);
    body.extend(tlv(0x02, &int_bytes(0)));
    body.extend(tlv(0x02, &int_bytes(0)));
    body.extend(tlv(0x30, vbs));
    let flags = m.flags & (FLAG_AUTH | FLAG_PRIV);
    Some(build_message(
        keys,
        m.user,
        m.msg_id,
        flags,
        engine_id,
        boots,
        time,
        salt,
        &tlv(0xa2, &body),
    ))
}

/// The request-id contents of the (plaintext) ScopedPDU, for a Report.
pub fn scoped_request_id(scoped: &[u8]) -> Option<Vec<u8>> {
    let (_, pdu) = scoped_pdu(scoped)?;
    request_id(pdu).map(<[u8]>::to_vec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc3414_key_localization() {
        // RFC 3414 A.3.1 / A.3.2: "maplesyrup", engine 00…02.
        let engine = hex("000000000000000000000002");
        let ku = password_to_key(AuthProtocol::Md5, b"maplesyrup");
        assert_eq!(ku, hex("9f af 32 83 88 4e 92 83 4e bc 98 47 d8 ed d9 63"));
        assert_eq!(
            localize(AuthProtocol::Md5, &ku, &engine),
            hex("52 6f 5e ed 9f cc e2 6f 89 64 c2 93 07 87 d8 2b")
        );
        let ku = password_to_key(AuthProtocol::Sha, b"maplesyrup");
        assert_eq!(ku, hex("9f b5 cc 03 81 49 7b 37 93 52 89 39 ff 78 8d 5d 79 14 52 11"));
        assert_eq!(
            localize(AuthProtocol::Sha, &ku, &engine),
            hex("66 95 fe bc 92 88 e3 62 82 23 5f c7 15 1f 12 84 97 b3 8f 3f")
        );
    }

    #[test]
    fn ciphers_roundtrip() {
        let key: Vec<u8> = (0..20).collect();
        let salt = [9u8; 8];
        for p in [PrivProtocol::Des, PrivProtocol::Aes] {
            for n in [1usize, 8, 15, 16, 17, 100] {
                let data: Vec<u8> = (0..n as u8).collect();
                let c = encrypt(p, &key, 3, 77, &salt, &data);
                assert_ne!(&c[..n.min(c.len())], &data[..]);
                let d = decrypt(p, &key, 3, 77, &salt, &c).unwrap();
                assert_eq!(&d[..n], &data[..], "{p:?} {n}");
            }
        }
        assert_eq!(decrypt(PrivProtocol::Des, &key, 0, 0, &salt, &[0; 7]), None);
    }

    #[test]
    fn build_and_verify() {
        let pdu = crate::snmp::trap_pdu(&[1, 3, 6, 1, 4, 1, 24681], &[(vec![1, 3, 6, 1, 2], "hi".into())], false);
        let engine = hex("80001f8880aabbccdd");
        for (auth, privacy) in [
            (AuthProtocol::None, PrivProtocol::None),
            (AuthProtocol::Md5, PrivProtocol::None),
            (AuthProtocol::Md5, PrivProtocol::Des),
            (AuthProtocol::Sha, PrivProtocol::Aes),
            (AuthProtocol::Sha, PrivProtocol::Des),
        ] {
            let c = Credentials {
                user: "nas",
                auth,
                auth_password: "authpass1",
                privacy,
                priv_password: "privpass1",
            };
            let b = build_trap(&c, &engine, 5, 1000, [1, 2, 3, 4, 5, 6, 7, 8], &pdu);
            let m = parse(&b).unwrap();
            assert_eq!(
                (m.engine_id, m.user, m.boots, m.time),
                (&engine[..], &b"nas"[..], 5, 1000)
            );
            assert_eq!(m.level(), (auth != AuthProtocol::None, privacy != PrivProtocol::None));
            let keys = Keys::localized(
                auth,
                &password_to_key(auth, b"authpass1"),
                privacy,
                &password_to_key(auth, b"privpass1"),
                &engine,
            );
            if auth != AuthProtocol::None {
                assert!(m.authentic(&b, &keys));
                let bad = Keys::localized(auth, &password_to_key(auth, b"wrongpass"), privacy, &[], &engine);
                assert!(!m.authentic(&b, &bad));
                let mut t = b.clone();
                let last = t.len() - 1;
                t[last] ^= 1;
                assert!(!parse(&t).unwrap().authentic(&t, &keys), "tampered");
            }
            let scoped = m.scoped_pdu(Some(&keys)).unwrap();
            let (tag, body) = scoped_pdu(&scoped).unwrap();
            assert_eq!((tag, body), (pdu[0], &pdu[2..]));
            if privacy != PrivProtocol::None {
                let wrong = Keys::localized(
                    auth,
                    &keys_ku(auth),
                    privacy,
                    &password_to_key(auth, b"otherpass"),
                    &engine,
                );
                let s = m.scoped_pdu(Some(&wrong));
                assert!(
                    s.map(|s| scoped_pdu(&s).is_none()).unwrap_or(true),
                    "wrong privacy key yields junk"
                );
                assert_eq!(m.scoped_pdu(None), Err(Refusal::UnsupportedLevel));
            }
        }
    }

    /// Traps sent by pysnmp 7.1 (user "qnapuser", "authpass1" / "privpass1").
    #[test]
    fn pysnmp_interop() {
        for (auth, privacy, h) in [
            (AuthProtocol::Md5, PrivProtocol::None, "3081c10201033011020400ed1b0e020300ffe30401010201030431302f040d80001f888059dc486145a263220201070201000408716e617075736572040cc5932a03a5ba6d26d9bb804a04003076040d80001f888059dc486145a263220400a763020400f3dd3c0201000201003055300d06082b06010201010300430100301a060a2b060106030101040100060c2b0601040181c069010200023028060d2b0601040181c069010201000104175b53746f726167655d204469736b203320697320686f74"),
            (AuthProtocol::Md5, PrivProtocol::Des, "3081d40201033011020400ed1b0f020300ffe304010302010304393037040d80001f888059dc486145a263220201080201000408716e617075736572040cf80dbfa040708c9cc9fd2905040800000008157319c3048180431cb8da5d7369e7dd5709b61d98e92f88033059e1bc407246de93a1dcab884e1345d7fb9d99ce95e443924d656d087a8f488372cd8b6e734eb03738e41c3ebcab9b5ac7a56c0164684950dcb799632c7ac08b20e09ceefbd37ef5c1ef2367725bbfbf2c1ad0e6ff290b3b79d347dd7b52cc430e380f5f2beefd5a4429f1cfb4"),
            (AuthProtocol::Sha, PrivProtocol::Aes, "3081cb0201033011020400ed1b10020300ffe304010302010304393037040d80001f888059dc486145a263220201090201000408716e617075736572040c170792aa37153f899769de790408ea4927059d12c9bd0478278e04009eddeca2d1a8e36df1e3948161975ad39fb67a2ba82553a5539f97f73d0c84865f041c8418ab14f62739ec2e4a142f2521a8b55f509b231e93399a886288867511f96b5900943723ccee083369c614f7fe48f3bf4bbd523ffb3d035c03e2c58b12c48f678ccf021cba3dd551641bc888264505f0"),
            (AuthProtocol::Sha, PrivProtocol::Des, "3081d40201033011020400ed1b11020300ffe304010302010304393037040d80001f888059dc486145a2632202010a0201000408716e617075736572040c45f499d98eabd9f0e30fab9004080000000a157319c4048180cc38095db6fba2370a02ef889e9d2072ef913dfdd62ec9eab0b7c15321ab7f0148bf89baa41d46f8370833ff79961683b1904e886f3d686a578b4576a8d76a4212d767acc587e1fadebb96af7aee9f174e56a3aec0473194d74beded3ff89219f03017716156bbc49ae28bb069278631586d7a9616650c48b1faa2d141f5da6d"),
        ] {
            let b = hex(h);
            let m = parse(&b).unwrap();
            assert_eq!(m.user, b"qnapuser");
            let keys = Keys::localized(
                auth,
                &password_to_key(auth, b"authpass1"),
                privacy,
                &password_to_key(auth, b"privpass1"),
                m.engine_id,
            );
            assert!(m.authentic(&b, &keys), "{auth:?} {privacy:?}");
            let scoped = m.scoped_pdu(Some(&keys)).unwrap();
            let (tag, body) = scoped_pdu(&scoped).unwrap();
            assert_eq!(tag, 0xa7);
            assert!(body.windows(8).any(|w| w == b"Disk 3 i"), "{auth:?} {privacy:?}");
        }
    }

    fn keys_ku(a: AuthProtocol) -> Vec<u8> {
        password_to_key(a, b"authpass1")
    }

    #[test]
    fn junk_never_panics() {
        let pdu = crate::snmp::trap_pdu(&[1, 3, 6], &[], false);
        let c = Credentials {
            user: "u",
            auth: AuthProtocol::Sha,
            auth_password: "authpass1",
            privacy: PrivProtocol::Aes,
            priv_password: "privpass1",
        };
        let b = build_trap(&c, b"engine", 1, 2, [0; 8], &pdu);
        for cut in 0..b.len() {
            let _ = parse(&b[..cut]);
        }
        assert_eq!(parse(b"\x30\x00"), Err(Refusal::Malformed));
    }
}
