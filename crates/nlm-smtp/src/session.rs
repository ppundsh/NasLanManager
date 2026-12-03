//! SMTP session state machine. The transport feeds it lines (without CR LF) and writes back
//! what it returns; it never does I/O itself, so it is tested without sockets.

/// Size limits for one connection.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Largest message accepted (bytes, after dot-unstuffing).
    pub max_message: usize,
    pub max_recipients: usize,
    /// Messages per connection.
    pub max_messages: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_message: 10 * 1024 * 1024,
            max_recipients: 100,
            max_messages: 100,
        }
    }
}

/// A message as received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    /// EHLO / HELO argument.
    pub helo: String,
    /// AUTH user name, if the client logged in.
    pub user: Option<String>,
    pub mail_from: String,
    pub rcpt_to: Vec<String>,
    pub data: Vec<u8>,
    /// The message came over TLS.
    pub tls: bool,
}

/// Who may send, and how the connection must be protected.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Required user name and password; None = any login (or none) is accepted.
    pub credentials: Option<(String, String)>,
    /// Offer STARTTLS (the transport can upgrade).
    pub starttls: bool,
    /// Refuse AUTH and MAIL until the connection is encrypted.
    pub require_tls: bool,
    /// The connection is already encrypted (implicit TLS).
    pub tls_active: bool,
}

/// Wrong passwords allowed per connection before it is closed.
const MAX_AUTH_FAILURES: u32 = 3;

/// What the transport must do after a line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Output {
    /// Reply to send (already CR LF terminated, possibly several lines).
    pub reply: Option<String>,
    /// A complete message to hand over (before the reply is sent).
    pub message: Option<Envelope>,
    /// Close the connection after sending the reply.
    pub close: bool,
    /// Start TLS after sending the reply, then call [`Session::tls_started`].
    pub starttls: bool,
    /// A login failed (the transport counts these across connections).
    pub auth_failed: bool,
}

impl Output {
    fn reply(s: impl Into<String>) -> Self {
        let mut r: String = s.into();
        r.push_str("\r\n");
        Self {
            reply: Some(r),
            ..Default::default()
        }
    }

    fn none() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Before EHLO/HELO.
    Fresh,
    /// After EHLO/HELO, no transaction.
    Ready,
    /// After MAIL FROM.
    Mail,
    /// Receiving the message body.
    Data,
    /// AUTH PLAIN waiting for the credentials line.
    AuthPlain,
    /// AUTH LOGIN waiting for the user name / the password.
    AuthLoginUser,
    AuthLoginPass,
}

#[derive(Debug)]
pub struct Session {
    host: String,
    limits: Limits,
    state: State,
    helo: String,
    user: Option<String>,
    from: String,
    rcpts: Vec<String>,
    data: Vec<u8>,
    /// The body grew past the limit: keep reading to the final dot, then refuse.
    too_big: bool,
    /// A body line ended in a bare LF (SMTP smuggling): the message is refused.
    bare_lf: bool,
    messages: usize,
    policy: Policy,
    authenticated: bool,
    /// AUTH LOGIN: the user name, waiting for the password.
    pending_user: Option<String>,
    auth_failures: u32,
}

/// Address inside `<…>` after a "FROM:" / "TO:" prefix; parameters (SIZE=…) are ignored.
fn path_arg(rest: &str) -> Option<String> {
    let rest = rest.trim_start();
    if let Some(inner) = rest.strip_prefix('<') {
        let end = inner.find('>')?;
        return Some(inner[..end].trim().to_string());
    }
    // Some clients omit the brackets.
    rest.split_whitespace().next().map(str::to_string)
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in bytes {
        if c == b'=' {
            break;
        }
        acc = (acc << 6) | val(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// User name and password from an AUTH PLAIN response ("authzid NUL authcid NUL passwd").
fn plain_credentials(b64: &str) -> Option<(String, String)> {
    let raw = b64_decode(b64)?;
    let parts: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    let user = parts.get(1).filter(|u| !u.is_empty()).or(parts.first())?;
    let pass = parts.get(2).copied().unwrap_or(b"");
    Some((
        String::from_utf8_lossy(user).into_owned(),
        String::from_utf8_lossy(pass).into_owned(),
    ))
}

fn b64_text(s: &str) -> Option<String> {
    b64_decode(s).map(|u| String::from_utf8_lossy(&u).into_owned())
}

/// Compares without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (*a.get(i).unwrap_or(&0) ^ *b.get(i).unwrap_or(&0)) as usize;
    }
    diff == 0
}

impl Session {
    pub fn new(host: &str, limits: Limits, policy: Policy) -> Self {
        Self {
            authenticated: false,
            pending_user: None,
            auth_failures: 0,
            policy,
            host: host.to_string(),
            limits,
            state: State::Fresh,
            helo: String::new(),
            user: None,
            from: String::new(),
            rcpts: Vec::new(),
            data: Vec::new(),
            too_big: false,
            bare_lf: false,
            messages: 0,
        }
    }

    /// The 220 banner sent when the client connects.
    pub fn greeting(&self) -> String {
        format!("220 {} NasLanManager ESMTP ready\r\n", self.host)
    }

    pub fn in_data(&self) -> bool {
        self.state == State::Data
    }

    /// The transport finished the TLS handshake after STARTTLS: start over (RFC 3207 §4.2).
    pub fn tls_started(&mut self) {
        self.policy.tls_active = true;
        self.state = State::Fresh;
        self.helo.clear();
        self.user = None;
        self.authenticated = false;
        self.reset_transaction();
    }

    /// Checks a login; on success remembers the user.
    fn login(&mut self, user: String, pass: &str) -> Output {
        self.state = State::Ready;
        let ok = match &self.policy.credentials {
            None => true,
            Some((u, p)) => same(u, &user) && same(p, pass),
        };
        if ok {
            self.authenticated = true;
            self.user = Some(user);
            return Output::reply("235 2.7.0 Authentication successful");
        }
        self.auth_failures += 1;
        let mut o = if self.auth_failures >= MAX_AUTH_FAILURES {
            let mut o = Output::reply("421 4.7.0 Too many authentication failures, closing");
            o.close = true;
            o
        } else {
            Output::reply("535 5.7.8 Authentication credentials invalid")
        };
        o.auth_failed = true;
        o
    }

    fn needs_tls(&self) -> bool {
        self.policy.require_tls && !self.policy.tls_active
    }

    fn reset_transaction(&mut self) {
        self.from.clear();
        self.rcpts.clear();
        self.data.clear();
        self.too_big = false;
        self.bare_lf = false;
        if self.state != State::Fresh {
            self.state = State::Ready;
        }
    }

    /// One line from the client, without its line ending; `crlf` tells whether it ended in
    /// CR LF (a bare LF inside a message is refused: SMTP smuggling, CVE-2023-51766 class).
    /// Bytes, because a message body need not be UTF-8.
    pub fn line(&mut self, line: &[u8], crlf: bool) -> Output {
        match self.state {
            State::Data => self.data_line(line, crlf),
            State::AuthPlain => {
                let s = String::from_utf8_lossy(line);
                self.state = State::Ready;
                if s.trim() == "*" {
                    return Output::reply("501 5.0.0 Authentication cancelled");
                }
                match plain_credentials(s.trim()) {
                    Some((u, p)) => self.login(u, &p),
                    None => Output::reply("501 5.5.2 Cannot decode response"),
                }
            }
            State::AuthLoginUser => {
                let s = String::from_utf8_lossy(line);
                if s.trim() == "*" {
                    self.state = State::Ready;
                    return Output::reply("501 5.0.0 Authentication cancelled");
                }
                self.pending_user = b64_text(s.trim());
                self.state = State::AuthLoginPass;
                Output::reply("334 UGFzc3dvcmQ6")
            }
            State::AuthLoginPass => {
                let s = String::from_utf8_lossy(line);
                if s.trim() == "*" {
                    self.state = State::Ready;
                    return Output::reply("501 5.0.0 Authentication cancelled");
                }
                let user = self.pending_user.take().unwrap_or_default();
                let pass = b64_text(s.trim()).unwrap_or_default();
                self.login(user, &pass)
            }
            _ => self.command(&String::from_utf8_lossy(line)),
        }
    }

    fn data_line(&mut self, line: &[u8], crlf: bool) -> Output {
        if !crlf || line.contains(&b'\r') {
            self.bare_lf = true;
        }
        // Only "<CR><LF>.<CR><LF>" ends the data.
        if line == b"." && crlf {
            self.state = State::Ready;
            if self.too_big {
                self.reset_transaction();
                return Output::reply("552 5.3.4 Message too big");
            }
            if self.bare_lf {
                self.reset_transaction();
                return Output::reply("554 5.6.11 Bare LF or CR in message is not allowed");
            }
            self.messages += 1;
            let env = Envelope {
                helo: self.helo.clone(),
                user: self.user.clone(),
                mail_from: std::mem::take(&mut self.from),
                rcpt_to: std::mem::take(&mut self.rcpts),
                data: std::mem::take(&mut self.data),
                tls: self.policy.tls_active,
            };
            let mut out = Output::reply("250 2.0.0 OK: queued as notification");
            out.message = Some(env);
            return out;
        }
        if self.too_big {
            return Output::none();
        }
        // Dot-stuffing (RFC 5321 §4.5.2).
        let line = line
            .strip_prefix(b".")
            .filter(|_| line.starts_with(b".."))
            .unwrap_or(line);
        if self.data.len() + line.len() + 2 > self.limits.max_message {
            self.too_big = true;
            self.data = Vec::new();
            return Output::none();
        }
        self.data.extend_from_slice(line);
        self.data.extend_from_slice(b"\r\n");
        Output::none()
    }

    fn command(&mut self, line: &str) -> Output {
        let line = line.trim_end();
        let (verb, rest) = match line.find(' ') {
            Some(i) => (&line[..i], &line[i + 1..]),
            None => (line, ""),
        };
        let verb = verb.to_ascii_uppercase();
        match verb.as_str() {
            "EHLO" | "HELO" => {
                self.helo = rest.trim().to_string();
                self.reset_transaction();
                self.state = State::Ready;
                if verb == "HELO" {
                    return Output::reply(format!("250 {}", self.host));
                }
                let mut lines = vec![
                    self.host.clone(),
                    format!("SIZE {}", self.limits.max_message),
                    "8BITMIME".into(),
                    "SMTPUTF8".into(),
                ];
                if self.policy.starttls && !self.policy.tls_active {
                    lines.push("STARTTLS".into());
                }
                if !self.needs_tls() {
                    lines.push("AUTH PLAIN LOGIN".into());
                    lines.push("AUTH=PLAIN LOGIN".into());
                }
                lines.push("HELP".into());
                let n = lines.len();
                let text: Vec<String> = lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| format!("250{}{l}", if i + 1 == n { ' ' } else { '-' }))
                    .collect();
                Output::reply(text.join("\r\n"))
            }
            "AUTH" => {
                if self.state == State::Fresh {
                    return Output::reply("503 5.5.1 Send EHLO first");
                }
                if self.state != State::Ready {
                    return Output::reply("503 5.5.1 Not during a transaction");
                }
                if self.needs_tls() {
                    return Output::reply("530 5.7.0 Must issue a STARTTLS command first");
                }
                if self.authenticated {
                    return Output::reply("503 5.5.1 Already authenticated");
                }
                let mut it = rest.split_whitespace();
                let mech = it.next().unwrap_or("").to_ascii_uppercase();
                let initial = it.next();
                match (mech.as_str(), initial) {
                    ("PLAIN", Some(i)) => match plain_credentials(i) {
                        Some((u, p)) => self.login(u, &p),
                        None => Output::reply("501 5.5.2 Cannot decode response"),
                    },
                    ("PLAIN", None) => {
                        self.state = State::AuthPlain;
                        Output::reply("334 ")
                    }
                    ("LOGIN", Some(i)) => {
                        self.pending_user = b64_text(i);
                        self.state = State::AuthLoginPass;
                        Output::reply("334 UGFzc3dvcmQ6")
                    }
                    ("LOGIN", None) => {
                        self.state = State::AuthLoginUser;
                        Output::reply("334 VXNlcm5hbWU6")
                    }
                    _ => Output::reply("504 5.5.4 Unrecognized authentication type"),
                }
            }
            "MAIL" => {
                if self.state == State::Fresh {
                    return Output::reply("503 5.5.1 Send EHLO first");
                }
                if self.state != State::Ready {
                    return Output::reply("503 5.5.1 Nested MAIL command");
                }
                if self.needs_tls() {
                    return Output::reply("530 5.7.0 Must issue a STARTTLS command first");
                }
                if self.policy.credentials.is_some() && !self.authenticated {
                    return Output::reply("530 5.7.0 Authentication required");
                }
                if self.messages >= self.limits.max_messages {
                    let mut o = Output::reply("421 4.7.0 Too many messages, closing");
                    o.close = true;
                    return o;
                }
                let Some(from) = rest
                    .get(..5)
                    .filter(|p| p.eq_ignore_ascii_case("FROM:"))
                    .and_then(|_| path_arg(&rest[5..]))
                else {
                    return Output::reply("501 5.5.4 Syntax: MAIL FROM:<address>");
                };
                // SIZE= declared too large.
                let size = rest
                    .split_whitespace()
                    .find_map(|p| p.strip_prefix("SIZE=").or_else(|| p.strip_prefix("size=")))
                    .and_then(|v| v.parse::<usize>().ok());
                if size.is_some_and(|s| s > self.limits.max_message) {
                    return Output::reply("552 5.3.4 Message too big");
                }
                self.from = from;
                self.state = State::Mail;
                Output::reply("250 2.1.0 OK")
            }
            "RCPT" => {
                if self.state != State::Mail {
                    return Output::reply("503 5.5.1 Need MAIL first");
                }
                let Some(to) = rest
                    .get(..3)
                    .filter(|p| p.eq_ignore_ascii_case("TO:"))
                    .and_then(|_| path_arg(&rest[3..]))
                else {
                    return Output::reply("501 5.5.4 Syntax: RCPT TO:<address>");
                };
                if self.rcpts.len() >= self.limits.max_recipients {
                    return Output::reply("452 4.5.3 Too many recipients");
                }
                self.rcpts.push(to);
                Output::reply("250 2.1.5 OK")
            }
            "DATA" => {
                if self.state != State::Mail || self.rcpts.is_empty() {
                    return Output::reply("503 5.5.1 Need RCPT first");
                }
                self.state = State::Data;
                self.data.clear();
                Output::reply("354 End data with <CR><LF>.<CR><LF>")
            }
            "RSET" => {
                self.reset_transaction();
                Output::reply("250 2.0.0 OK")
            }
            "NOOP" => Output::reply("250 2.0.0 OK"),
            "VRFY" => Output::reply("252 2.1.5 Cannot verify, but will accept"),
            "HELP" => Output::reply("214 2.0.0 EHLO HELO AUTH MAIL RCPT DATA RSET NOOP QUIT"),
            "QUIT" => {
                let mut o = Output::reply("221 2.0.0 Bye");
                o.close = true;
                o
            }
            "STARTTLS" => {
                if !self.policy.starttls || self.policy.tls_active {
                    return Output::reply("502 5.5.1 TLS not available");
                }
                if self.state == State::Fresh {
                    return Output::reply("503 5.5.1 Send EHLO first");
                }
                let mut o = Output::reply("220 2.0.0 Ready to start TLS");
                o.starttls = true;
                o
            }
            "" => Output::reply("500 5.5.2 Empty command"),
            _ => Output::reply("502 5.5.1 Command not implemented"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(s: &mut Session, line: &str) -> Output {
        s.line(line.as_bytes(), true)
    }

    fn code(o: &Output) -> &str {
        &o.reply.as_deref().unwrap_or("")[..3]
    }

    #[test]
    fn a_full_conversation() {
        let mut s = Session::new("nlm.local", Limits::default(), Policy::default());
        assert!(s.greeting().starts_with("220 "));
        assert_eq!(code(&feed(&mut s, "MAIL FROM:<a@b>")), "503");
        let ehlo = feed(&mut s, "EHLO nas");
        assert!(ehlo.reply.as_ref().unwrap().contains("AUTH PLAIN LOGIN"));
        // AUTH PLAIN with an initial response: "\0admin\0secret".
        assert_eq!(code(&feed(&mut s, "AUTH PLAIN AGFkbWluAHNlY3JldA==")), "235");
        assert_eq!(code(&feed(&mut s, "mail from:<nas@qnap.local> SIZE=1200")), "250");
        assert_eq!(code(&feed(&mut s, "DATA")), "503");
        assert_eq!(code(&feed(&mut s, "RCPT TO:<me@pc>")), "250");
        assert_eq!(code(&feed(&mut s, "DATA")), "354");
        assert!(s.in_data());
        assert_eq!(feed(&mut s, "Subject: hi"), Output::none());
        feed(&mut s, "");
        feed(&mut s, "..leading dot");
        let done = feed(&mut s, ".");
        assert_eq!(code(&done), "250");
        let m = done.message.unwrap();
        assert_eq!(m.mail_from, "nas@qnap.local");
        assert_eq!(m.rcpt_to, vec!["me@pc".to_string()]);
        assert_eq!(m.user.as_deref(), Some("admin"));
        assert_eq!(m.helo, "nas");
        assert_eq!(m.data, b"Subject: hi\r\n\r\n.leading dot\r\n");
        // A second message on the same connection.
        assert_eq!(code(&feed(&mut s, "MAIL FROM:<>")), "250");
        assert_eq!(code(&feed(&mut s, "RSET")), "250");
        let q = feed(&mut s, "QUIT");
        assert!(q.close);
    }

    #[test]
    fn auth_login_and_limits() {
        let mut s = Session::new(
            "h",
            Limits {
                max_message: 20,
                max_recipients: 1,
                max_messages: 1,
            },
            Policy::default(),
        );
        feed(&mut s, "HELO x");
        assert_eq!(code(&feed(&mut s, "AUTH LOGIN")), "334");
        assert_eq!(code(&feed(&mut s, "YWRtaW4=")), "334");
        assert_eq!(code(&feed(&mut s, "cGFzcw==")), "235");
        assert_eq!(code(&feed(&mut s, "AUTH CRAM-MD5")), "503", "already logged in");
        assert_eq!(code(&feed(&mut s, "MAIL FROM:<a> SIZE=99")), "552");
        feed(&mut s, "MAIL FROM:<a>");
        feed(&mut s, "RCPT TO:<b>");
        assert_eq!(code(&feed(&mut s, "RCPT TO:<c>")), "452");
        feed(&mut s, "DATA");
        feed(&mut s, "0123456789");
        feed(&mut s, "0123456789");
        let o = feed(&mut s, ".");
        assert_eq!(code(&o), "552");
        assert!(o.message.is_none());
        feed(&mut s, "MAIL FROM:<a>");
        feed(&mut s, "RCPT TO:<b>");
        feed(&mut s, "DATA");
        assert!(feed(&mut s, ".").message.is_some());
        let o = feed(&mut s, "MAIL FROM:<a>");
        assert_eq!(code(&o), "421");
        assert!(o.close);
        assert_eq!(code(&feed(&mut s, "BOGUS")), "502");
        assert_eq!(code(&feed(&mut s, "STARTTLS")), "502");
    }

    #[test]
    fn smuggling_is_refused() {
        let mut s = Session::new("h", Limits::default(), Policy::default());
        feed(&mut s, "EHLO x");
        feed(&mut s, "MAIL FROM:<a>");
        feed(&mut s, "RCPT TO:<b>");
        feed(&mut s, "DATA");
        feed(&mut s, "Subject: one");
        // "\n.\n" does not end the data, and taints the message.
        assert_eq!(s.line(b".", false), Output::none());
        assert!(s.in_data());
        s.line(b"MAIL FROM:<evil>", false);
        let o = feed(&mut s, ".");
        assert_eq!(code(&o), "554");
        assert!(o.message.is_none());
        // The next message is clean again.
        feed(&mut s, "MAIL FROM:<a>");
        feed(&mut s, "RCPT TO:<b>");
        feed(&mut s, "DATA");
        let o = feed(&mut s, ".");
        assert!(o.message.is_some());
        assert!(!o.message.unwrap().tls);
    }

    #[test]
    fn base64() {
        assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64_decode("aGk").unwrap(), b"hi");
        assert!(b64_decode("@@").is_none());
        assert_eq!(
            plain_credentials("AGFkbWluAHNlY3JldA=="),
            Some(("admin".into(), "secret".into()))
        );
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "abcd"));
    }

    #[test]
    fn credentials_and_starttls() {
        let policy = Policy {
            credentials: Some(("admin".into(), "secret".into())),
            starttls: true,
            require_tls: true,
            tls_active: false,
        };
        let mut s = Session::new("h", Limits::default(), policy);
        let ehlo = feed(&mut s, "EHLO nas").reply.unwrap();
        assert!(ehlo.contains("STARTTLS") && !ehlo.contains("AUTH"), "{ehlo}");
        assert!(ehlo.ends_with("250 HELP\r\n"));
        assert_eq!(code(&feed(&mut s, "AUTH PLAIN AGFkbWluAHNlY3JldA==")), "530");
        assert_eq!(code(&feed(&mut s, "MAIL FROM:<a>")), "530");
        let st = feed(&mut s, "STARTTLS");
        assert_eq!(code(&st), "220");
        assert!(st.starttls);
        s.tls_started();
        assert_eq!(code(&feed(&mut s, "MAIL FROM:<a>")), "503", "EHLO again after TLS");
        let ehlo = feed(&mut s, "EHLO nas").reply.unwrap();
        assert!(!ehlo.contains("STARTTLS") && ehlo.contains("AUTH PLAIN"));
        assert_eq!(code(&feed(&mut s, "MAIL FROM:<a>")), "530", "login first");
        // Wrong password (LOGIN), then right one (PLAIN).
        feed(&mut s, "AUTH LOGIN");
        feed(&mut s, "YWRtaW4=");
        let bad = feed(&mut s, "d3Jvbmc=");
        assert_eq!(code(&bad), "535");
        assert!(bad.auth_failed);
        assert_eq!(code(&feed(&mut s, "AUTH PLAIN AGFkbWluAHNlY3JldA==")), "235");
        assert_eq!(code(&feed(&mut s, "MAIL FROM:<a>")), "250");
        // Three failures close the connection.
        let mut s = Session::new(
            "h",
            Limits::default(),
            Policy {
                credentials: Some(("u".into(), "p".into())),
                ..Default::default()
            },
        );
        feed(&mut s, "EHLO x");
        // "\0u\0x" base64
        assert_eq!(code(&feed(&mut s, "AUTH PLAIN AHUAeA==")), "535");
        assert_eq!(code(&feed(&mut s, "AUTH PLAIN AHUAeA==")), "535");
        let o = feed(&mut s, "AUTH PLAIN AHUAeA==");
        assert_eq!(code(&o), "421");
        assert!(o.close);
    }
}
