//! The receivers' TLS certificate: self-signed, generated on first use for the direct link's
//! host address, kept in the encrypted store (the private key never touches a plain file).
//! Valid 825 days; replaced automatically 30 days before it expires, when the host address
//! changes, or on request ([`renew`]). RSA 2048: QTS 4.3 offers only DHE_RSA / RSA key exchange
//! (no elliptic curves, 2026-11-22), which needs an RSA certificate; modern clients use it with
//! ECDHE_RSA.

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;
use std::net::Ipv4Addr;
use std::sync::Arc;

pub const SECRET_CERT: &str = "smtp.tls.cert";
pub const SECRET_KEY: &str = "smtp.tls.key";
/// Address the stored certificate was made for (a new host address gets a new one).
pub const SECRET_HOST: &str = "smtp.tls.host";
/// [`CertInfo`] as JSON.
pub const SECRET_INFO: &str = "smtp.tls.info";

use nlm_core::smtp::CertInfo;

/// Where the certificate is kept (the app's encrypted store; a map in tests).
pub trait Secrets {
    fn get(&self, name: &str) -> Option<Vec<u8>>;
    fn put(&self, name: &str, value: &[u8]) -> Result<(), String>;
}

/// "AB:CD:…" SHA-256 of the certificate, for comparing with what the NAS shows.
pub fn fingerprint(der: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, der);
    d.as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// What the stored certificate is (None: none yet).
pub fn info(store: &dyn Secrets) -> Option<CertInfo> {
    serde_json::from_slice(&store.get(SECRET_INFO)?).ok()
}

/// Why a new certificate is needed now (None: the stored one is fine).
pub fn needs_new(store: &dyn Secrets, host: Ipv4Addr, now: i64) -> Option<&'static str> {
    let Some(i) = info(store) else {
        return Some("none yet");
    };
    if store.get(SECRET_CERT).is_none() || store.get(SECRET_KEY).is_none() {
        return Some("incomplete");
    }
    if i.host != host.to_string() {
        return Some("host address changed");
    }
    if i.due(now) {
        return Some("expires soon");
    }
    if i.key != KEY_KIND {
        return Some("key type changed");
    }
    None
}

pub const KEY_KIND: &str = "RSA 2048";

/// A new RSA 2048 key as PKCS#8 DER.
fn rsa_key() -> Result<Vec<u8>, String> {
    use rsa::pkcs8::EncodePrivateKey;
    let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).map_err(|e| e.to_string())?;
    Ok(key.to_pkcs8_der().map_err(|e| e.to_string())?.as_bytes().to_vec())
}

/// PEM text for DER bytes.
pub fn pem(label: &str, der: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::new();
    for c in der.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                b64.push(A[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                b64.push('=');
            }
        }
    }
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// Makes and stores a new certificate for `host`.
pub fn renew(store: &dyn Secrets, host: Ipv4Addr, name: &str, now: i64) -> Result<CertInfo, String> {
    let mut params = rcgen::CertificateParams::new(vec![name.to_string()]).map_err(|e| e.to_string())?;
    params
        .subject_alt_names
        .push(rcgen::SanType::IpAddress(std::net::IpAddr::V4(host)));
    let subject = format!("NasLanManager {host}");
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, subject.clone());
    let at = |t: i64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(t.max(0) as u64);
    // A day of slack for a NAS whose clock is slightly behind.
    let (from, until) = (now - 86_400, now + CertInfo::VALID_SECS);
    params.not_before = at(from).into();
    params.not_after = at(until).into();
    let der = rsa_key()?;
    let key = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
        &rustls::pki_types::PrivatePkcs8KeyDer::from(der.clone()),
        &rcgen::PKCS_RSA_SHA256,
    )
    .map_err(|e| e.to_string())?;
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    let (cert, key) = (cert.der().to_vec(), der);
    let info = CertInfo {
        key: KEY_KIND.into(),
        subject,
        host: host.to_string(),
        not_before: from,
        not_after: until,
        fingerprint: fingerprint(&cert),
    };
    store.put(SECRET_CERT, &cert)?;
    store.put(SECRET_KEY, &key)?;
    store.put(SECRET_HOST, host.to_string().as_bytes())?;
    store.put(SECRET_INFO, &serde_json::to_vec(&info).map_err(|e| e.to_string())?)?;
    Ok(info)
}

/// DER certificate, PKCS#8 key, and Some(reason) when it was just made.
pub type Certificate = (Vec<u8>, Vec<u8>, Option<&'static str>);

/// The stored certificate for `host`, renewed first when needed. Returns the DER certificate,
/// the PKCS#8 key, and Some(reason) when it was just made.
pub fn certificate(store: &dyn Secrets, host: Ipv4Addr, name: &str, now: i64) -> Result<Certificate, String> {
    let made = match needs_new(store, host, now) {
        Some(why) => {
            renew(store, host, name, now)?;
            Some(why)
        }
        None => None,
    };
    match (store.get(SECRET_CERT), store.get(SECRET_KEY)) {
        (Some(c), Some(k)) => Ok((c, k, made)),
        _ => Err("certificate not stored".into()),
    }
}

/// What a TLS ClientHello offers (cipher suites, groups, versions, signature algorithms).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hello {
    pub client_version: u16,
    pub suites: Vec<u16>,
    /// None: no supported_groups extension (a client without elliptic curves).
    pub groups: Option<Vec<u16>>,
    pub versions: Vec<u16>,
    pub sigalgs: Vec<u16>,
}

/// Suites rustls (ring) serves: TLS 1.3, ECDHE with AES-GCM / ChaCha20.
const MODERN_SUITES: [u16; 9] = [0x1301, 0x1302, 0x1303, 0xc02b, 0xc02c, 0xc02f, 0xc030, 0xcca8, 0xcca9];
/// X25519, P-256, P-384.
const MODERN_GROUPS: [u16; 3] = [0x001d, 0x0017, 0x0018];

impl Hello {
    pub fn parse(b: &[u8]) -> Option<Hello> {
        let u16_at = |i: usize| -> Option<u16> { Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?])) };
        let list =
            |start: usize, len: usize| -> Vec<u16> { (0..len / 2).filter_map(|k| u16_at(start + 2 * k)).collect() };
        // Record header: 0x16, version, length; handshake: 0x01 ClientHello.
        if *b.first()? != 0x16 || *b.get(5)? != 0x01 {
            return None;
        }
        let mut h = Hello::default();
        let mut i = 9;
        h.client_version = u16_at(i)?;
        i += 2 + 32;
        i += 1 + *b.get(i)? as usize; // session id
        let cs_len = u16_at(i)? as usize;
        h.suites = list(i + 2, cs_len);
        i += 2 + cs_len;
        i += 1 + *b.get(i)? as usize; // compression
        let Some(ext_len) = u16_at(i) else { return Some(h) };
        let end = (i + 2 + ext_len as usize).min(b.len());
        i += 2;
        while i + 4 <= end {
            let (t, l) = (u16_at(i)?, u16_at(i + 2)? as usize);
            let body = i + 4;
            match t {
                0x000a => h.groups = Some(list(body + 2, u16_at(body)? as usize)),
                0x000d => h.sigalgs = list(body + 2, u16_at(body)? as usize),
                0x002b => h.versions = list(body + 1, *b.get(body)? as usize),
                _ => {}
            }
            i = body + l;
        }
        Some(h)
    }

    /// rustls can serve this client.
    pub fn modern(&self) -> bool {
        let tls13 = self.suites.iter().any(|s| (0x1301..=0x1303).contains(s));
        let suite = self.suites.iter().any(|s| MODERN_SUITES.contains(s));
        let group = self
            .groups
            .as_ref()
            .is_some_and(|g| g.iter().any(|x| MODERN_GROUPS.contains(x)));
        suite && (group || (tls13 && self.groups.is_some()))
    }

    /// One line for logs: the offered suites by name where known.
    pub fn summary(&self) -> String {
        let name = |s: &u16| match s {
            0x0035 => "AES256-SHA".to_string(),
            0x002f => "AES128-SHA".to_string(),
            0x0039 => "DHE-RSA-AES256-SHA".to_string(),
            0x0033 => "DHE-RSA-AES128-SHA".to_string(),
            0x009c => "AES128-GCM-SHA256".to_string(),
            0x009d => "AES256-GCM-SHA384".to_string(),
            0x009e => "DHE-RSA-AES128-GCM-SHA256".to_string(),
            0x009f => "DHE-RSA-AES256-GCM-SHA384".to_string(),
            0x003c => "AES128-SHA256".to_string(),
            0x003d => "AES256-SHA256".to_string(),
            other => format!("{other:04x}"),
        };
        format!(
            "TLS {:04x}, suites [{}], groups {}",
            self.client_version,
            self.suites.iter().map(name).collect::<Vec<_>>().join(" "),
            match &self.groups {
                None => "none (no elliptic curves)".to_string(),
                Some(g) => format!(
                    "[{}]",
                    g.iter().map(|x| format!("{x:04x}")).collect::<Vec<_>>().join(" ")
                ),
            }
        )
    }
}

/// Legacy TLS through the system stack (SChannel on Windows): TLS 1.2 minimum.
pub fn legacy_acceptor(cert: &[u8], key: &[u8]) -> Result<tokio_native_tls::TlsAcceptor, String> {
    let id = native_tls::Identity::from_pkcs8(pem("CERTIFICATE", cert).as_bytes(), pem("PRIVATE KEY", key).as_bytes())
        .map_err(|e| format!("legacy TLS identity: {e}"))?;
    let a = native_tls::TlsAcceptor::builder(id)
        .min_protocol_version(Some(native_tls::Protocol::Tlsv12))
        .build()
        .map_err(|e| format!("legacy TLS: {e}"))?;
    Ok(tokio_native_tls::TlsAcceptor::from(a))
}

/// TLS 1.2 / 1.3 server configuration for a certificate.
pub fn server_config(cert: &[u8], key: &[u8]) -> Result<Arc<ServerConfig>, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec())),
        )
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(cfg))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Map(pub Mutex<HashMap<String, Vec<u8>>>);

    impl Secrets for Map {
        fn get(&self, name: &str) -> Option<Vec<u8>> {
            self.0.lock().unwrap().get(name).cloned()
        }
        fn put(&self, name: &str, value: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().insert(name.into(), value.to_vec());
            Ok(())
        }
    }

    fn hello(suites: &[u16], groups: Option<&[u16]>) -> Vec<u8> {
        let mut h = vec![0x03, 0x03];
        h.extend([0u8; 32]);
        h.push(0); // session id
        h.extend(((suites.len() * 2) as u16).to_be_bytes());
        for s in suites {
            h.extend(s.to_be_bytes());
        }
        h.extend([0x01, 0x00]); // compression: null
        let mut ext = Vec::new();
        if let Some(g) = groups {
            ext.extend([0x00, 0x0a]);
            ext.extend(((g.len() * 2 + 2) as u16).to_be_bytes());
            ext.extend(((g.len() * 2) as u16).to_be_bytes());
            for x in g {
                ext.extend(x.to_be_bytes());
            }
        }
        h.extend((ext.len() as u16).to_be_bytes());
        h.extend(ext);
        let mut rec = vec![0x16, 0x03, 0x01];
        rec.extend(((h.len() + 4) as u16).to_be_bytes());
        rec.extend([0x01, 0x00]);
        rec.extend((h.len() as u16).to_be_bytes());
        rec.extend(h);
        rec
    }

    #[test]
    fn client_hello_routing() {
        // QTS 4.3 (seen 2026-11-22): DHE / RSA suites only, no groups.
        let qnap = [
            0x39, 0x38, 0x35, 0x16, 0x13, 0x0a, 0x33, 0x32, 0x2f, 0x07, 0x05, 0x04, 0xff,
        ];
        let h = Hello::parse(&hello(&qnap, None)).unwrap();
        assert_eq!(h.groups, None);
        assert!(!h.modern());
        assert!(h.summary().contains("AES256-SHA") && h.summary().contains("no elliptic curves"));
        // A modern client.
        let h = Hello::parse(&hello(&[0x1301, 0xc02f, 0x0035], Some(&[0x001d, 0x0017]))).unwrap();
        assert!(h.modern());
        // ECDHE suites but only a curve ring lacks (P-521).
        assert!(!Hello::parse(&hello(&[0xc02f], Some(&[0x0019]))).unwrap().modern());
        assert!(Hello::parse(b"EHLO x").is_none());
    }

    #[test]
    fn pem_encoding() {
        assert_eq!(pem("X", b"hello"), "-----BEGIN X-----\naGVsbG8=\n-----END X-----\n");
        assert_eq!(pem("X", b"hi!"), "-----BEGIN X-----\naGkh\n-----END X-----\n");
    }

    #[test]
    fn lifecycle() {
        let m = Map::default();
        let h = Ipv4Addr::new(192, 168, 137, 1);
        let now = 1_800_000_000;
        assert!(info(&m).is_none());
        let (c1, k1, made) = certificate(&m, h, "pc", now).unwrap();
        assert_eq!(made, Some("none yet"));
        assert!(server_config(&c1, &k1).is_ok());
        let i = info(&m).unwrap();
        assert_eq!(i.host, "192.168.137.1");
        assert_eq!(i.days_left(now), 825);
        assert_eq!(i.key, KEY_KIND);
        assert!(legacy_acceptor(&c1, &k1).is_ok());
        assert_eq!(i.fingerprint, fingerprint(&c1));
        // Kept while valid.
        let (c2, _, made) = certificate(&m, h, "pc", now + 86_400).unwrap();
        assert_eq!((c1 == c2, made), (true, None));
        // Renewed 30 days before the end, and for a new host address.
        let late = i.not_after - 29 * 86_400;
        let (c3, _, made) = certificate(&m, h, "pc", late).unwrap();
        assert_eq!(made, Some("expires soon"));
        assert_ne!(c1, c3);
        assert_eq!(info(&m).unwrap().days_left(late), 825);
        let (_, _, made) = certificate(&m, Ipv4Addr::new(10, 77, 0, 1), "pc", late).unwrap();
        assert_eq!(made, Some("host address changed"));
        // On request.
        let before = info(&m).unwrap().fingerprint;
        renew(&m, Ipv4Addr::new(10, 77, 0, 1), "pc", late).unwrap();
        assert_ne!(info(&m).unwrap().fingerprint, before);
    }
}
