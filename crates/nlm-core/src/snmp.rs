//! SNMP message building shared by the service (inform acknowledgements, tests) and
//! `nlm-cli snmp send-test`.

fn len_bytes(n: usize) -> Vec<u8> {
    if n < 0x80 {
        vec![n as u8]
    } else if n < 0x100 {
        vec![0x81, n as u8]
    } else {
        vec![0x82, (n >> 8) as u8, n as u8]
    }
}

/// One BER tag-length-value.
pub fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    v.extend(len_bytes(body.len()));
    v.extend_from_slice(body);
    v
}

/// Minimal two's-complement big-endian INTEGER contents.
pub fn int_bytes(v: i64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let mut i = 0;
    while i < 7 && ((b[i] == 0 && b[i + 1] & 0x80 == 0) || (b[i] == 0xff && b[i + 1] & 0x80 != 0)) {
        i += 1;
    }
    b[i..].to_vec()
}

const SNMP_TRAP_OID: [u32; 11] = [1, 3, 6, 1, 6, 3, 1, 1, 4, 1, 0];
const SYS_UPTIME: [u32; 9] = [1, 3, 6, 1, 2, 1, 1, 3, 0];

pub fn oid_bytes(o: &[u32]) -> Vec<u8> {
    let mut out = vec![(o[0] * 40 + o[1]) as u8];
    for &x in &o[2..] {
        let mut chunk = vec![(x & 0x7f) as u8];
        let mut v = x >> 7;
        while v > 0 {
            chunk.insert(0, (v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        out.extend(chunk);
    }
    out
}

/// An SNMPv2c Trap (or Inform) with text varbinds, request id 42.
pub fn build_v2c_trap(community: &str, trap_oid: &[u32], varbinds: &[(Vec<u32>, String)], inform: bool) -> Vec<u8> {
    let mut m = tlv(0x02, &[1]);
    m.extend(tlv(0x04, community.as_bytes()));
    m.extend(trap_pdu(trap_oid, varbinds, inform));
    tlv(0x30, &m)
}

/// A BER reader over a byte slice (definite lengths only; never panics on bad input).
pub struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }

    pub fn done(&self) -> bool {
        self.i >= self.b.len()
    }

    /// The next (tag, contents).
    pub fn tlv(&mut self) -> Option<(u8, &'a [u8])> {
        let tag = *self.b.get(self.i)?;
        let mut i = self.i + 1;
        let first = *self.b.get(i)?;
        i += 1;
        let len = if first < 0x80 {
            first as usize
        } else {
            let n = (first & 0x7f) as usize;
            if n == 0 || n > 4 {
                return None;
            }
            let mut l = 0usize;
            for _ in 0..n {
                l = (l << 8) | *self.b.get(i)? as usize;
                i += 1;
            }
            l
        };
        let body = self.b.get(i..i.checked_add(len)?)?;
        self.i = i + len;
        Some((tag, body))
    }

    pub fn expect(&mut self, tag: u8) -> Option<&'a [u8]> {
        match self.tlv()? {
            (t, b) if t == tag => Some(b),
            _ => None,
        }
    }
}

/// INTEGER contents (up to 8 bytes).
pub fn int(b: &[u8]) -> Option<i64> {
    if b.is_empty() || b.len() > 8 {
        return None;
    }
    let mut v: i64 = if b[0] & 0x80 != 0 { -1 } else { 0 };
    for x in b {
        v = (v << 8) | *x as i64;
    }
    Some(v)
}

/// The varbind list of a trap: sysUpTime.0, snmpTrapOID.0, then the given text values.
fn trap_varbinds(trap_oid: &[u32], varbinds: &[(Vec<u32>, String)]) -> Vec<u8> {
    let vb = |name: &[u32], val: Vec<u8>| {
        let mut b = tlv(0x06, &oid_bytes(name));
        b.extend(val);
        tlv(0x30, &b)
    };
    let mut list = vb(&SYS_UPTIME, tlv(0x43, &[0x01, 0x00]));
    list.extend(vb(&SNMP_TRAP_OID, tlv(0x06, &oid_bytes(trap_oid))));
    for (n, v) in varbinds {
        list.extend(vb(n, tlv(0x04, v.as_bytes())));
    }
    list
}

/// An SNMPv2-Trap-PDU (0xa7) or InformRequest-PDU (0xa6), request id 42.
pub fn trap_pdu(trap_oid: &[u32], varbinds: &[(Vec<u32>, String)], inform: bool) -> Vec<u8> {
    let mut pdu = tlv(0x02, &int_bytes(42));
    pdu.extend(tlv(0x02, &[0]));
    pdu.extend(tlv(0x02, &[0]));
    pdu.extend(tlv(0x30, &trap_varbinds(trap_oid, varbinds)));
    tlv(if inform { 0xa6 } else { 0xa7 }, &pdu)
}
