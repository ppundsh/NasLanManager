//! A received e-mail as a notification: subject → title, text body → body, a severity guessed
//! from words NAS alerts use, the raw message kept for "view source".

use crate::session::Envelope;
use mail_parser::MessageParser;
use nlm_core::notification::{NewNotification, Severity, Source};

/// Words (lower case) that mark a severity, most severe first. QNAP writes "[Error]",
/// "[Warning]" and similar into subjects; Chinese firmware uses the translated words.
const LEVELS: [(Severity, &[&str]); 3] = [
    (
        Severity::Critical,
        &["critical", "emergency", "嚴重", "緊急", "严重", "紧急"],
    ),
    (
        Severity::Error,
        &[
            "error", "fail", "failed", "failure", "錯誤", "失敗", "错误", "失败", "異常", "异常",
        ],
    ),
    (Severity::Warning, &["warning", "warn", "警告"]),
];

/// Severity from the subject first, then the start of the body.
pub fn guess_severity(subject: &str, body: &str) -> Severity {
    let head: String = body.chars().take(400).collect();
    for text in [subject, head.as_str()] {
        let lower = text.to_lowercase();
        for (sev, words) in LEVELS {
            if words.iter().any(|w| contains_word(&lower, w)) {
                return sev;
            }
        }
    }
    Severity::Info
}

/// `w` occurs as a whole word (ASCII words need non-letters around them; CJK words need not).
fn contains_word(text: &str, w: &str) -> bool {
    if !w.is_ascii() {
        return text.contains(w);
    }
    let mut start = 0;
    while let Some(i) = text[start..].find(w) {
        let a = start + i;
        let b = a + w.len();
        let before = text[..a].chars().next_back();
        let after = text[b..].chars().next();
        let letter = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
        if !letter(before) && !letter(after) {
            return true;
        }
        start = b;
    }
    false
}

/// Crude HTML to text for HTML-only mails: drops tags, script / style, decodes a few entities.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let tag_end = rest[i..].find('>').map(|j| i + j + 1).unwrap_or(rest.len());
        let tag = rest[i..tag_end].to_ascii_lowercase();
        rest = &rest[tag_end..];
        for skip in ["script", "style"] {
            if tag.starts_with(&format!("<{skip}")) {
                let close = format!("</{skip}");
                rest = rest
                    .to_ascii_lowercase()
                    .find(&close)
                    .and_then(|k| rest[k..].find('>').map(|j| &rest[k + j + 1..]))
                    .unwrap_or("");
            }
        }
        if tag.starts_with("<br") || tag.starts_with("</p") || tag.starts_with("</div") || tag.starts_with("</tr") {
            out.push('\n');
        }
    }
    out.push_str(rest);
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Trims lines, drops trailing spaces and runs of more than one empty line.
fn tidy(text: &str) -> String {
    let mut out = Vec::new();
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 || out.is_empty() {
                continue;
            }
            out.push(String::new());
        } else {
            blank = 0;
            out.push(line.to_string());
        }
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// Builds the notification for a received message. `peer` is the sender's IP address.
pub fn to_notification(env: &Envelope, peer: &str, received_at: i64) -> NewNotification {
    let parsed = MessageParser::default().parse(&env.data[..]);
    let ours = parsed
        .as_ref()
        .and_then(|m| m.header_raw("X-Mailer"))
        .is_some_and(|v| v.trim().starts_with("NasLanManager"));
    let (subject, body, from, message_id) = match &parsed {
        Some(m) => {
            let subject = m.subject().unwrap_or("").trim().to_string();
            let body = m
                .body_text(0)
                .map(|t| t.into_owned())
                .or_else(|| m.body_html(0).map(|h| html_to_text(&h)))
                .unwrap_or_default();
            let from = m
                .from()
                .and_then(|a| a.first())
                .and_then(|a| match (a.name(), a.address()) {
                    (Some(n), Some(addr)) => Some(format!("{n} <{addr}>")),
                    (None, Some(addr)) => Some(addr.to_string()),
                    (Some(n), None) => Some(n.to_string()),
                    _ => None,
                });
            (subject, body, from, m.message_id().map(str::to_string))
        }
        None => (
            String::new(),
            String::from_utf8_lossy(&env.data).into_owned(),
            None,
            None,
        ),
    };
    let body = tidy(&body);
    let title = if subject.is_empty() {
        body.lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim().to_string())
            .unwrap_or_else(|| "(no subject)".into())
    } else {
        subject.clone()
    };
    let sender = from.unwrap_or_else(|| {
        if env.mail_from.is_empty() {
            "-".to_string()
        } else {
            env.mail_from.clone()
        }
    });
    NewNotification {
        source: Source::Smtp,
        origin: format!("{sender} ({peer})"),
        severity: guess_severity(&subject, &body),
        title,
        body,
        tags: {
            let mut t = vec!["email".to_string()];
            if env.tls {
                t.push("tls".into());
            }
            if env.user.is_some() {
                t.push("auth".into());
            }
            if ours {
                t.push(nlm_core::forward::FORWARDED_TAG.into());
            }
            t
        },
        raw: Some(env.data.clone()),
        dedupe_key: message_id.map(|id| format!("smtp:{id}")),
        received_at,
    }
    .clamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(data: &str) -> Envelope {
        Envelope {
            helo: "NAS".into(),
            user: None,
            mail_from: "nas@local".into(),
            rcpt_to: vec!["me@pc".into()],
            data: data.replace('\n', "\r\n").into_bytes(),
            tls: false,
        }
    }

    #[test]
    fn qnap_style_mail() {
        // Encoded-word subject (UTF-8 base64) and a base64 UTF-8 body, as QTS sends.
        let mail = "From: \"NAS\" <nas@qnap.local>\n\
To: me@pc\n\
Subject: =?UTF-8?B?W05BU10gW+itpuWRil0g56Gs56KfIDMg5rqr5bqm6YGO6auY?=\n\
Message-ID: <abc@nas>\n\
MIME-Version: 1.0\n\
Content-Type: text/plain; charset=UTF-8\n\
Content-Transfer-Encoding: base64\n\
\n\
56Gs56KfIDMg55qE5rqr5bqm5bey6YGUIDYwwrBD44CC\n";
        let n = to_notification(&env(mail), "192.168.137.92", 100);
        assert_eq!(n.title, "[NAS] [警告] 硬碟 3 溫度過高");
        assert_eq!(n.body, "硬碟 3 的溫度已達 60°C。");
        assert_eq!(n.severity, Severity::Warning);
        assert_eq!(n.origin, "NAS <nas@qnap.local> (192.168.137.92)");
        assert_eq!(n.dedupe_key.as_deref(), Some("smtp:abc@nas"));
        assert_eq!(n.source, Source::Smtp);
        assert!(n.raw.is_some());
    }

    #[test]
    fn html_only_and_no_subject() {
        let mail = "From: nas@local\n\
Content-Type: text/html; charset=utf-8\n\
\n\
<html><style>p{}</style><body><p>Backup job &quot;Daily&quot; failed</p><br>Retry later</body></html>\n";
        let n = to_notification(&env(mail), "10.0.0.2", 0);
        assert_eq!(n.title, "Backup job \"Daily\" failed");
        assert_eq!(n.body, "Backup job \"Daily\" failed\n\nRetry later");
        assert_eq!(n.severity, Severity::Error);
        assert_eq!(n.dedupe_key, None);
    }

    #[test]
    fn severity_words() {
        assert_eq!(guess_severity("[Error] Volume degraded", ""), Severity::Error);
        assert_eq!(guess_severity("Critical: RAID failed", ""), Severity::Critical);
        assert_eq!(guess_severity("terror", ""), Severity::Info, "whole words only");
        assert_eq!(
            guess_severity("Firmware update", "warning: reboot needed"),
            Severity::Warning
        );
        assert_eq!(guess_severity("備份失敗", ""), Severity::Error);
        assert_eq!(guess_severity("Test mail", ""), Severity::Info);
    }

    #[test]
    fn tidy_lines() {
        assert_eq!(tidy("\n\na  \n\n\n\nb\n\n"), "a\n\nb");
    }
}
