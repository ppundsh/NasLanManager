//! TLS for the receivers, per connection: rustls for clients with modern key exchange
//! (ECDHE / TLS 1.3); the system stack (SChannel on Windows, TLS 1.2 minimum) for clients that
//! offer only old ones, such as QTS 4.3 (DHE_RSA / RSA with AES-CBC-SHA, no elliptic curves),
//! when that is allowed. The choice is made from the ClientHello, read without consuming it.

use crate::tls::{legacy_acceptor, server_config, Hello};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Acceptors for one certificate.
#[derive(Clone)]
pub struct Acceptors {
    modern: tokio_rustls::TlsAcceptor,
    legacy: Option<tokio_native_tls::TlsAcceptor>,
    pub fingerprint: String,
}

impl Acceptors {
    pub fn new(cert: &[u8], key: &[u8], allow_legacy: bool) -> Result<Self, String> {
        let modern = tokio_rustls::TlsAcceptor::from(server_config(cert, key)?);
        let legacy = if allow_legacy {
            Some(legacy_acceptor(cert, key)?)
        } else {
            None
        };
        Ok(Self {
            modern,
            legacy,
            fingerprint: crate::tls::fingerprint(cert),
        })
    }
}

/// A connection, before or after TLS.
pub enum Stream {
    Plain(TcpStream),
    Modern(Box<tokio_rustls::server::TlsStream<TcpStream>>),
    Legacy(Box<tokio_native_tls::TlsStream<TcpStream>>),
}

impl Stream {
    pub fn is_tls(&self) -> bool {
        !matches!(self, Stream::Plain(_))
    }
}

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Modern(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
            Stream::Legacy(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Stream::Modern(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
            Stream::Legacy(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_flush(cx),
            Stream::Modern(s) => Pin::new(s.as_mut()).poll_flush(cx),
            Stream::Legacy(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Modern(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
            Stream::Legacy(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Handshake on `tcp`. Returns the stream and how it was made (for the status).
pub async fn accept(acc: &Acceptors, tcp: TcpStream) -> std::io::Result<(Stream, String)> {
    let mut first = vec![0u8; 8192];
    let hello = match tokio::time::timeout(Duration::from_secs(10), tcp.peek(&mut first)).await {
        Ok(Ok(n)) => Hello::parse(&first[..n]),
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(std::io::Error::other("no TLS ClientHello within 10 s")),
    };
    let err = |what: String| std::io::Error::other(what);
    // Unparsable (fragmented) hellos go to rustls, which reports properly.
    let modern = hello.as_ref().is_none_or(Hello::modern);
    let offered = hello.as_ref().map(Hello::summary).unwrap_or_else(|| "?".into());
    if modern {
        return match tokio::time::timeout(HANDSHAKE_TIMEOUT, acc.modern.accept(tcp)).await {
            Ok(Ok(s)) => {
                let version = match s.get_ref().1.protocol_version() {
                    Some(rustls::ProtocolVersion::TLSv1_3) => "TLS 1.3",
                    Some(rustls::ProtocolVersion::TLSv1_2) => "TLS 1.2",
                    _ => "TLS",
                };
                let suite = s
                    .get_ref()
                    .1
                    .negotiated_cipher_suite()
                    .map(|c| format!("{:?}", c.suite()))
                    .unwrap_or_default();
                Ok((Stream::Modern(Box::new(s)), format!("{version} {suite}")))
            }
            Ok(Err(e)) => Err(err(format!("TLS handshake: {e} (client offered: {offered})"))),
            Err(_) => Err(err("TLS handshake timed out".into())),
        };
    }
    let Some(legacy) = &acc.legacy else {
        return Err(err(format!(
            "the client offers only old TLS ({offered}); allow legacy TLS in the settings to accept it"
        )));
    };
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, legacy.accept(tcp)).await {
        Ok(Ok(s)) => Ok((
            Stream::Legacy(Box::new(s)),
            format!("legacy TLS 1.2 via the system TLS stack ({offered})"),
        )),
        Ok(Err(e)) => Err(err(format!("legacy TLS handshake: {e} (client offered: {offered})"))),
        Err(_) => Err(err("legacy TLS handshake timed out".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A client that offers only AES256-SHA with RSA key exchange (like QTS 4.3) gets the
    /// legacy stack; with legacy off it is refused with a clear reason. (The client is
    /// OpenSSL, which is not available on Windows.)
    #[cfg(not(windows))]
    #[tokio::test]
    async fn legacy_client() {
        let m = crate::tls::tests::Map::default();
        let (cert, key, _) = crate::tls::certificate(&m, std::net::Ipv4Addr::LOCALHOST, "pc", crate::now()).unwrap();
        for allow in [true, false] {
            let acc = Acceptors::new(&cert, &key, allow).unwrap();
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (tcp, _) = l.accept().await.unwrap();
                match accept(&acc, tcp).await {
                    Ok((mut s, how)) => {
                        s.write_all(b"220 hi\r\n").await.unwrap();
                        s.flush().await.unwrap();
                        Ok(how)
                    }
                    Err(e) => Err(e.to_string()),
                }
            });
            let client = tokio::task::spawn_blocking(move || {
                let mut b = openssl::ssl::SslConnector::builder(openssl::ssl::SslMethod::tls()).unwrap();
                b.set_verify(openssl::ssl::SslVerifyMode::NONE);
                // No ECDHE: like the NAS.
                b.set_cipher_list("AES256-SHA:AES128-SHA").unwrap();
                b.set_max_proto_version(Some(openssl::ssl::SslVersion::TLS1_2)).unwrap();
                let tcp = std::net::TcpStream::connect(addr).unwrap();
                let mut s = b.build().connect("localhost", tcp).map_err(|e| e.to_string())?;
                let mut buf = [0u8; 8];
                std::io::Read::read_exact(&mut s, &mut buf).map_err(|e| e.to_string())?;
                Ok::<_, String>(String::from_utf8_lossy(&buf).into_owned())
            });
            let (srv, cli) = (server.await.unwrap(), client.await.unwrap());
            if allow {
                assert!(srv.as_ref().unwrap().starts_with("legacy"), "{srv:?}");
                assert_eq!(cli.unwrap(), "220 hi\r\n");
            } else {
                assert!(srv.unwrap_err().contains("only old TLS"));
                assert!(cli.is_err());
            }
        }
    }

    /// A modern client goes to rustls.
    #[tokio::test]
    async fn modern_client() {
        let m = crate::tls::tests::Map::default();
        let (cert, key, _) = crate::tls::certificate(&m, std::net::Ipv4Addr::LOCALHOST, "pc", crate::now()).unwrap();
        let acc = Acceptors::new(&cert, &key, true).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = l.accept().await.unwrap();
            let (mut s, how) = accept(&acc, tcp).await.unwrap();
            let mut b = [0u8; 2];
            s.read_exact(&mut b).await.unwrap();
            how
        });
        let mut roots = rustls::RootCertStore::empty();
        roots.add(rustls::pki_types::CertificateDer::from(cert)).unwrap();
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut s = tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(
                rustls::pki_types::ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into()),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap();
        s.write_all(b"ok").await.unwrap();
        assert!(server.await.unwrap().starts_with("TLS 1.3"));
    }
}
