//! SMTP client for forwarding by e-mail: plain, STARTTLS or implicit TLS, AUTH PLAIN or
//! LOGIN, one message per connection, UTF-8 subject (RFC 2047) and base64 body.

use crate::httpc::{connect, tls, SendError};
use nlm_core::config::SmtpSecurity;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const TIMEOUT: Duration = Duration::from_secs(30);
/// A whole delivery (connect to QUIT). A server that answers just often enough to beat
/// [`TIMEOUT`] must not hold the forwarding worker (one at a time) for long.
const SESSION_TIMEOUT: Duration = Duration::from_secs(120);
/// Lines of one reply (EHLO answers have a dozen or so).
const MAX_REPLY_LINES: usize = 128;

pub struct Target<'a> {
    pub host: &'a str,
    pub port: u16,
    pub security: SmtpSecurity,
    pub username: &'a str,
    pub password: &'a str,
    pub verify_tls: bool,
    pub from: &'a str,
    pub to: &'a [String],
}

pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// RFC 2047 encoded-word(s) for a header value that is not plain ASCII.
pub fn encode_header(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
        return s.to_string();
    }
    // Encoded words of at most 75 characters: 45 bytes of UTF-8 each, cut at char boundaries.
    let mut words = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if cur.len() + ch.len_utf8() > 45 {
            words.push(format!("=?UTF-8?B?{}?=", b64(cur.as_bytes())));
            cur.clear();
        }
        cur.push(if ch.is_control() { ' ' } else { ch });
    }
    if !cur.is_empty() {
        words.push(format!("=?UTF-8?B?{}?=", b64(cur.as_bytes())));
    }
    words.join("\r\n ")
}

/// "Sun, 22 Nov 2026 03:15:00 +0000".
pub fn rfc2822(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    const WD: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MO: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} +0000",
        WD[days.rem_euclid(7) as usize],
        d,
        MO[(m - 1) as usize],
        y,
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// The whole message (headers and base64 body), CRLF line ends.
pub fn message(from: &str, to: &[String], subject: &str, body: &str, now: i64, id: &str) -> String {
    let text = body.replace("\r\n", "\n").replace('\n', "\r\n");
    let encoded = b64(text.as_bytes());
    let mut lines = Vec::new();
    for chunk in encoded.as_bytes().chunks(76) {
        lines.push(String::from_utf8_lossy(chunk).into_owned());
    }
    format!(
        "From: NasLanManager <{from}>\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{id}@naslanmanager>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\nX-Mailer: NasLanManager/{}\r\nAuto-Submitted: auto-generated\r\n\r\n{}\r\n",
        to.join(", "),
        encode_header(subject),
        rfc2822(now),
        env!("CARGO_PKG_VERSION"),
        lines.join("\r\n")
    )
}

struct Conn<S> {
    s: S,
    buf: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Conn<S> {
    /// One reply (multi-line "250-…" until "250 …").
    async fn reply(&mut self) -> Result<(u16, Vec<String>), SendError> {
        let mut lines = Vec::new();
        loop {
            let line = loop {
                if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                    let l = String::from_utf8_lossy(&self.buf[..i]).into_owned();
                    self.buf.drain(..i + 2);
                    break l;
                }
                if self.buf.len() > 64 * 1024 {
                    return Err(SendError::temporary("mail server: reply too long"));
                }
                let mut chunk = [0u8; 4096];
                let n = match tokio::time::timeout(TIMEOUT, self.s.read(&mut chunk)).await {
                    Ok(Ok(0)) => return Err(SendError::temporary("mail server closed the connection")),
                    Ok(Ok(n)) => n,
                    Ok(Err(e)) => return Err(SendError::temporary(format!("mail server: {e}"))),
                    Err(_) => return Err(SendError::temporary("mail server did not answer in time")),
                };
                self.buf.extend_from_slice(&chunk[..n]);
            };
            let code: u16 = line
                .get(..3)
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| SendError::temporary(format!("mail server: unexpected reply {line:?}")))?;
            let more = line.as_bytes().get(3) == Some(&b'-');
            if lines.len() >= MAX_REPLY_LINES {
                return Err(SendError::temporary("mail server: reply has too many lines"));
            }
            lines.push(line.get(4..).unwrap_or("").to_string());
            if !more {
                return Ok((code, lines));
            }
        }
    }

    async fn send(&mut self, data: &[u8]) -> Result<(), SendError> {
        match tokio::time::timeout(TIMEOUT, async {
            self.s.write_all(data).await?;
            self.s.flush().await
        })
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(SendError::temporary(format!("mail server: {e}"))),
            Err(_) => Err(SendError::temporary("mail server: sending timed out")),
        }
    }

    /// Sends a command (shown as `shown` in errors) and expects one of `ok`.
    async fn expect(&mut self, line: &str, shown: &str, ok: &[u16]) -> Result<Vec<String>, SendError> {
        self.send(format!("{line}\r\n").as_bytes()).await?;
        let (code, text) = self.reply().await?;
        if ok.contains(&code) {
            return Ok(text);
        }
        let message = format!("mail server refused {shown}: {code} {}", text.join(" "));
        // 4xx: try again later; 5xx: permanent.
        Err(if code >= 500 {
            SendError::permanent(message)
        } else {
            SendError::temporary(message)
        })
    }

    async fn greeting(&mut self) -> Result<(), SendError> {
        match self.reply().await? {
            (220, _) => Ok(()),
            (c, t) => Err(SendError::temporary(format!(
                "mail server greeting: {c} {}",
                t.join(" ")
            ))),
        }
    }

    async fn ehlo(&mut self) -> Result<Vec<String>, SendError> {
        self.expect("EHLO naslanmanager", "EHLO", &[250]).await
    }

    /// Login (when a user name is set), envelope and data.
    async fn deliver(&mut self, t: &Target<'_>, caps: &[String], msg: &str) -> Result<(), SendError> {
        if !t.username.is_empty() {
            let auth: Vec<String> = caps
                .iter()
                .filter_map(|c| c.strip_prefix("AUTH ").or_else(|| c.strip_prefix("AUTH=")))
                .flat_map(|m| m.split(' ').map(|x| x.to_ascii_uppercase()))
                .collect();
            if auth.iter().any(|m| m == "PLAIN") {
                let token = b64(format!("\0{}\0{}", t.username, t.password).as_bytes());
                self.expect(&format!("AUTH PLAIN {token}"), "the login", &[235]).await?;
            } else if auth.iter().any(|m| m == "LOGIN") {
                self.expect("AUTH LOGIN", "the login", &[334]).await?;
                self.expect(&b64(t.username.as_bytes()), "the user name", &[334])
                    .await?;
                self.expect(&b64(t.password.as_bytes()), "the login", &[235]).await?;
            } else {
                return Err(SendError::permanent("the mail server offers no PLAIN or LOGIN login"));
            }
        }
        self.expect(&format!("MAIL FROM:<{}>", t.from), "the sender", &[250])
            .await?;
        for r in t.to {
            self.expect(&format!("RCPT TO:<{r}>"), &format!("recipient {r}"), &[250, 251])
                .await?;
        }
        self.expect("DATA", "DATA", &[354]).await?;
        // Dot-stuffing: a line starting with "." gets another (base64 never does, headers might).
        let mut data = String::with_capacity(msg.len() + 8);
        for line in msg.split("\r\n") {
            if line.starts_with('.') {
                data.push('.');
            }
            data.push_str(line);
            data.push_str("\r\n");
        }
        // `msg` ends with CRLF, so the split left an empty last line: drop its CRLF.
        data.truncate(data.len() - 2);
        data.push_str(".\r\n");
        self.send(data.as_bytes()).await?;
        match self.reply().await? {
            (250, _) => {}
            (c, text) => {
                let m = format!("mail server refused the message: {c} {}", text.join(" "));
                return Err(if c >= 500 {
                    SendError::permanent(m)
                } else {
                    SendError::temporary(m)
                });
            }
        }
        let _ = self.send(b"QUIT\r\n").await;
        Ok(())
    }
}

fn bad_address(s: &str) -> bool {
    s.contains(['\r', '\n', '<', '>']) || !nlm_core::forward::valid_email(s)
}

pub async fn send(t: &Target<'_>, subject: &str, body: &str, now: i64, id: &str) -> Result<(), SendError> {
    send_within(t, subject, body, now, id, SESSION_TIMEOUT).await
}

async fn send_within(
    t: &Target<'_>,
    subject: &str,
    body: &str,
    now: i64,
    id: &str,
    limit: Duration,
) -> Result<(), SendError> {
    match tokio::time::timeout(limit, session(t, subject, body, now, id)).await {
        Ok(r) => r,
        Err(_) => Err(SendError::temporary("mail server: delivery took too long")),
    }
}

async fn session(t: &Target<'_>, subject: &str, body: &str, now: i64, id: &str) -> Result<(), SendError> {
    if bad_address(t.from) || t.to.iter().any(|r| bad_address(r)) {
        return Err(SendError::permanent("invalid e-mail address"));
    }
    if t.username.contains(['\r', '\n']) || t.password.contains(['\r', '\n']) {
        return Err(SendError::permanent("invalid login"));
    }
    let msg = message(t.from, t.to, subject, body, now, id);
    let tcp = connect(t.host, t.port, TIMEOUT).await?;
    match t.security {
        SmtpSecurity::Tls => {
            let s = tls(tcp, t.host, t.verify_tls, TIMEOUT).await?;
            let mut c = Conn { s, buf: Vec::new() };
            c.greeting().await?;
            let caps = c.ehlo().await?;
            c.deliver(t, &caps, &msg).await
        }
        SmtpSecurity::StartTls => {
            let mut c = Conn {
                s: tcp,
                buf: Vec::new(),
            };
            c.greeting().await?;
            let caps = c.ehlo().await?;
            if !caps.iter().any(|x| x.eq_ignore_ascii_case("STARTTLS")) {
                return Err(SendError::permanent("the mail server does not offer STARTTLS"));
            }
            c.expect("STARTTLS", "STARTTLS", &[220]).await?;
            if !c.buf.is_empty() {
                // Data before the handshake would be injected into the TLS session.
                return Err(SendError::permanent("mail server sent data before TLS (refused)"));
            }
            let s = tls(c.s, t.host, t.verify_tls, TIMEOUT).await?;
            let mut c = Conn { s, buf: Vec::new() };
            let caps = c.ehlo().await?;
            c.deliver(t, &caps, &msg).await
        }
        SmtpSecurity::None => {
            let mut c = Conn {
                s: tcp,
                buf: Vec::new(),
            };
            c.greeting().await?;
            let caps = c.ehlo().await?;
            c.deliver(t, &caps, &msg).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that never ends a multi-line reply must not grow memory without bound.
    #[tokio::test]
    async fn endless_multiline_reply_is_refused() {
        let (client, mut server) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            let mut many = Vec::new();
            for _ in 0..5_000 {
                many.extend_from_slice(b"250-x\r\n");
            }
            many.extend_from_slice(b"250 end\r\n");
            let _ = server.write_all(&many).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let mut c = Conn {
            s: client,
            buf: Vec::new(),
        };
        assert!(c.reply().await.is_err());
    }

    /// A server that trickles bytes (each read within the per-read timeout) still cannot
    /// hold the single forwarding worker longer than the session limit.
    #[tokio::test]
    async fn trickling_server_hits_the_session_limit() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            loop {
                if s.write_all(b"2").await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let to = vec!["me@example.com".to_string()];
        let t = Target {
            host: "127.0.0.1",
            port,
            security: SmtpSecurity::None,
            username: "",
            password: "",
            verify_tls: true,
            from: "nas@example.com",
            to: &to,
        };
        let started = std::time::Instant::now();
        let r = send_within(&t, "s", "b", 0, "id", Duration::from_millis(400)).await;
        assert!(r.is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn encodings() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_header("Disk full"), "Disk full");
        let h = encode_header("[警告] 硬碟 3 溫度過高，請檢查風扇與機箱散熱");
        assert!(h.starts_with("=?UTF-8?B?") && h.contains("\r\n "));
        assert!(h.split("\r\n ").all(|w| w.len() <= 75));
        assert_eq!(rfc2822(0), "Thu, 01 Jan 1970 00:00:00 +0000");
        assert_eq!(rfc2822(1_795_284_000), "Sat, 21 Nov 2026 18:00:00 +0000");
        let m = message("nas@example.com", &["me@example.com".into()], "T", "a\n.b", 0, "x1");
        assert!(m.contains("Content-Transfer-Encoding: base64\r\n"));
        assert!(m.ends_with("\r\n"));
    }

    /// A scripted server: checks the dialogue of a plain session with AUTH LOGIN.
    #[tokio::test]
    async fn plain_session_with_login() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut c = Conn { s, buf: Vec::new() };
            let mut log = Vec::new();
            c.send(b"220 test ESMTP\r\n").await.unwrap();
            let mut data = false;
            let mut line = String::new();
            loop {
                let mut b = [0u8; 1];
                if c.s.read(&mut b).await.unwrap() == 0 {
                    break;
                }
                line.push(b[0] as char);
                if !line.ends_with("\r\n") {
                    continue;
                }
                let l = line.trim_end().to_string();
                line.clear();
                if data {
                    if l == "." {
                        data = false;
                        c.send(b"250 queued\r\n").await.unwrap();
                    } else {
                        log.push(format!("D:{l}"));
                    }
                    continue;
                }
                log.push(l.clone());
                let answer: &[u8] = match l.split(' ').next().unwrap() {
                    "EHLO" => b"250-test\r\n250 AUTH LOGIN\r\n",
                    "AUTH" => b"334 VXNlcm5hbWU6\r\n",
                    "dXNlcg==" => b"334 UGFzc3dvcmQ6\r\n",
                    "cHc=" => b"235 ok\r\n",
                    "MAIL" | "RCPT" => b"250 ok\r\n",
                    "DATA" => {
                        data = true;
                        b"354 go\r\n"
                    }
                    "QUIT" => {
                        c.send(b"221 bye\r\n").await.unwrap();
                        break;
                    }
                    _ => b"500 what\r\n",
                };
                c.send(answer).await.unwrap();
            }
            log
        });
        let to = vec!["me@example.com".to_string()];
        let t = Target {
            host: "127.0.0.1",
            port,
            security: SmtpSecurity::None,
            username: "user",
            password: "pw",
            verify_tls: true,
            from: "nas@example.com",
            to: &to,
        };
        send(&t, "[Error] 硬碟", "line\n.dot", 0, "t1").await.unwrap();
        let log = server.await.unwrap();
        assert_eq!(
            &log[..6],
            [
                "EHLO naslanmanager",
                "AUTH LOGIN",
                "dXNlcg==",
                "cHc=",
                "MAIL FROM:<nas@example.com>",
                "RCPT TO:<me@example.com>"
            ]
        );
        assert!(log.iter().any(|l| l.starts_with("D:Subject: =?UTF-8?B?")));
        // Injection through an address is refused before connecting.
        let to = vec!["me@example.com>\r\nRCPT TO:<x@y.z".to_string()];
        let t = Target { to: &to, ..t };
        assert!(send(&t, "s", "b", 0, "t2").await.unwrap_err().permanent);
    }
}
