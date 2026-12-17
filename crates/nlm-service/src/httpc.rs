//! A small HTTP/1.1 client for forwarding (Telegram, Discord, ntfy, Pushover, webhooks): one
//! request per connection, TLS through rustls with the Mozilla root store (webpki-roots), or a
//! custom verifier that accepts any certificate when asked (a home server with a self-signed
//! one). No proxies, no redirects.

use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_RESPONSE: usize = 256 * 1024;

/// A failed send: `permanent` when retrying cannot help (bad token, unknown chat…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendError {
    pub permanent: bool,
    pub message: String,
}

impl SendError {
    pub fn temporary(m: impl Into<String>) -> Self {
        Self {
            permanent: false,
            message: m.into(),
        }
    }

    pub fn permanent(m: impl Into<String>) -> Self {
        Self {
            permanent: true,
            message: m.into(),
        }
    }
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with '/'.
    pub path: String,
}

pub fn parse_url(s: &str) -> Result<Url, SendError> {
    let bad = || SendError::permanent("invalid URL");
    let (tls, rest) = if let Some(r) = s.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = s.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(bad());
    };
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad());
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        // No user:password@ in URLs (it would travel in clear in logs).
        return Err(SendError::permanent("credentials in the URL are not supported"));
    }
    let tail = tail.split('#').next().unwrap_or("");
    let path = if tail.is_empty() {
        "/".to_string()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_string()
    };
    let default = if tls { 443 } else { 80 };
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']').ok_or_else(bad)?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().map_err(|_| bad())?,
            None if after.is_empty() => default,
            None => return Err(bad()),
        };
        (h.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().map_err(|_| bad())?),
            None => (authority.to_string(), default),
        }
    };
    if host.is_empty() || port == 0 {
        return Err(bad());
    }
    Ok(Url { tls, host, port, path })
}

#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Client TLS settings: the Mozilla roots, or (verify = false) any certificate.
pub fn client_config(verify: bool) -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2 and 1.3");
    let cfg = if verify {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
            .with_no_client_auth()
    };
    Arc::new(cfg)
}

pub async fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, SendError> {
    match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
        Ok(Ok(s)) => {
            let _ = s.set_nodelay(true);
            Ok(s)
        }
        Ok(Err(e)) => Err(SendError::temporary(format!("cannot connect to {host}:{port}: {e}"))),
        Err(_) => Err(SendError::temporary(format!("connecting to {host}:{port} timed out"))),
    }
}

pub async fn tls(
    tcp: TcpStream,
    host: &str,
    verify: bool,
    timeout: Duration,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, SendError> {
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| SendError::permanent(format!("invalid server name {host}")))?;
    let c = tokio_rustls::TlsConnector::from(client_config(verify));
    match tokio::time::timeout(timeout, c.connect(name, tcp)).await {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) => {
            let text = e.to_string();
            // A certificate problem will not go away by itself.
            let permanent = text.contains("certificate") || text.contains("Certificate");
            Err(SendError {
                permanent,
                message: format!("TLS with {host}: {text}"),
            })
        }
        Err(_) => Err(SendError::temporary(format!("TLS with {host} timed out"))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    /// The raw body (downloads).
    pub bytes: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// One request; the response body is cut at 256 KB.
pub async fn request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: &[u8],
    verify: bool,
    timeout: Duration,
) -> Result<Response, SendError> {
    request_max(method, url, headers, body, verify, timeout, MAX_RESPONSE).await
}

/// A GET that follows up to 5 redirects (to https only), body up to `max` bytes.
pub async fn download(
    url: &str,
    headers: &[(&str, String)],
    timeout: Duration,
    max: usize,
) -> Result<Response, SendError> {
    let mut url = url.to_string();
    for _ in 0..6 {
        let r = request_max("GET", &url, headers, b"", true, timeout, max).await?;
        match (r.status, r.header("location")) {
            (301 | 302 | 303 | 307 | 308, Some(loc)) if loc.starts_with("https://") => url = loc.to_string(),
            (301 | 302 | 303 | 307 | 308, _) => return Err(SendError::permanent("redirect to a non-https address")),
            _ => return Ok(r),
        }
    }
    Err(SendError::permanent("too many redirects"))
}

#[allow(clippy::too_many_arguments)]
pub async fn request_max(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: &[u8],
    verify: bool,
    timeout: Duration,
    max: usize,
) -> Result<Response, SendError> {
    let u = parse_url(url)?;
    let host_header = if u.host.contains(':') {
        format!("[{}]", u.host)
    } else {
        u.host.clone()
    };
    let host_header = if u.port == if u.tls { 443 } else { 80 } {
        host_header
    } else {
        format!("{host_header}:{}", u.port)
    };
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: NasLanManager/{}\r\nAccept: */*\r\nConnection: close\r\nContent-Length: {}\r\n",
        u.path,
        env!("CARGO_PKG_VERSION"),
        body.len()
    );
    for (k, v) in headers {
        if v.contains(['\r', '\n']) || k.contains(['\r', '\n', ':']) {
            return Err(SendError::permanent("invalid header"));
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let tcp = connect(&u.host, u.port, timeout).await?;
    let work = async {
        if u.tls {
            let s = tls(tcp, &u.host, verify, timeout).await?;
            exchange(s, head.as_bytes(), body, max).await
        } else {
            exchange(tcp, head.as_bytes(), body, max).await
        }
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(r) => r,
        Err(_) => Err(SendError::temporary(format!("{} did not answer in time", u.host))),
    }
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut s: S,
    head: &[u8],
    body: &[u8],
    max: usize,
) -> Result<Response, SendError> {
    let io = |e: std::io::Error| SendError::temporary(format!("connection: {e}"));
    s.write_all(head).await.map_err(io)?;
    s.write_all(body).await.map_err(io)?;
    s.flush().await.map_err(io)?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match s.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > max.saturating_add(16 * 1024) {
                    return Err(SendError::permanent("response too large"));
                }
            }
            // Servers often close TLS without close_notify: what arrived counts.
            Err(_) if !buf.is_empty() => break,
            Err(e) => return Err(io(e)),
        }
    }
    parse_response(&buf)
}

pub fn parse_response(buf: &[u8]) -> Result<Response, SendError> {
    let bad = || SendError::temporary("invalid HTTP response");
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(bad)?;
    let head = std::str::from_utf8(&buf[..end]).map_err(|_| bad())?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(bad)?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let raw = &buf[end + 4..];
    let body = if chunked { dechunk(raw) } else { raw.to_vec() };
    Ok(Response {
        status,
        body: String::from_utf8_lossy(&body[..body.len().min(MAX_RESPONSE)]).into_owned(),
        headers,
        bytes: body,
    })
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&b[..i])
            .ok()
            .and_then(|s| usize::from_str_radix(s.split(';').next().unwrap_or("").trim(), 16).ok());
        let Some(n) = size else { break };
        if n == 0 {
            break;
        }
        let start = i + 2;
        // `n` is the peer's number: never add it unchecked (usize::MAX would wrap).
        let stop = start + n.min(b.len() - start);
        out.extend_from_slice(&b[start..stop]);
        b = &b[(stop + 2).min(b.len())..];
    }
    out
}

/// Success, or the error for an HTTP status (with a short excerpt of the answer).
pub fn check(r: &Response, what: &str) -> Result<(), SendError> {
    if (200..300).contains(&r.status) {
        return Ok(());
    }
    let excerpt: String = r.body.chars().filter(|c| !c.is_control()).take(200).collect();
    let message = format!("{what}: HTTP {} {excerpt}", r.status).trim().to_string();
    // Rate limits and server trouble pass; other client errors are configuration problems.
    if matches!(r.status, 408 | 425 | 429) || r.status >= 500 {
        Err(SendError::temporary(message))
    } else {
        Err(SendError::permanent(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hostile chunk size (up to usize::MAX) must not overflow or panic; the body is cut
    /// at what was actually received.
    #[test]
    fn dechunk_survives_huge_chunk_sizes() {
        assert_eq!(dechunk(b"ffffffffffffffff\r\nabc\r\n0\r\n\r\n"), b"abc\r\n0\r\n\r\n");
        assert_eq!(dechunk(b"fffffffffffffffe\r\nxy"), b"xy");
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), b"abcde");
        assert_eq!(dechunk(b"10000000000000000\r\nabc"), b"");
    }

    #[test]
    fn urls() {
        let u = parse_url("https://api.telegram.org/bot1:x/sendMessage").unwrap();
        assert_eq!(
            (u.tls, u.host.as_str(), u.port, u.path.as_str()),
            (true, "api.telegram.org", 443, "/bot1:x/sendMessage")
        );
        let u = parse_url("http://192.168.1.5:8080?x=1#frag").unwrap();
        assert_eq!((u.tls, u.port, u.path.as_str()), (false, 8080, "/?x=1"));
        let u = parse_url("https://[fe80::1]:8443/a").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("fe80::1", 8443));
        for bad in [
            "ftp://x",
            "https://",
            "https://user:pw@host/",
            "https://a b/",
            "http://h:0/",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn responses() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "ok"));
        let r = parse_response(
            b"HTTP/1.1 400 Bad\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nchat\r\na\r\n not found\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!(r.body, "chat not found");
        let e = check(&r, "Telegram").unwrap_err();
        assert!(e.permanent && e.message.contains("HTTP 400 chat not found"));
        let r = Response {
            status: 429,
            body: String::new(),
            headers: vec![],
            bytes: vec![],
        };
        assert!(!check(&r, "x").unwrap_err().permanent);
        assert!(parse_response(b"garbage").is_err());
    }

    #[tokio::test]
    async fn plain_http_roundtrip() {
        use tokio::io::AsyncReadExt;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            s.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 4\r\n\r\ndone")
                .await
                .unwrap();
            req
        });
        let r = request(
            "POST",
            &format!("http://{addr}/hook"),
            &[("Content-Type", "application/json".into())],
            b"{\"a\":1}",
            true,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!((r.status, r.body.as_str()), (201, "done"));
        let req = server.await.unwrap();
        assert!(req.starts_with("POST /hook HTTP/1.1\r\n"));
        assert!(req.contains("Content-Length: 7\r\n") && req.ends_with("{\"a\":1}"));
        assert!(
            request("POST", "http://127.0.0.1:1/x", &[], b"", true, Duration::from_secs(2))
                .await
                .is_err()
        );
        assert!(
            request(
                "POST",
                "http://h/x",
                &[("X", "a\r\nInjected: 1".into())],
                b"",
                true,
                Duration::from_secs(1)
            )
            .await
            .unwrap_err()
            .permanent
        );
    }
}
