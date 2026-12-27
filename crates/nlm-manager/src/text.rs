//! UI strings (Traditional Chinese / English / Japanese: the user's choice, or the Windows
//! display language) and
//! toast XML building. Platform-neutral so it can be tested anywhere.

use nlm_core::notification::{Notification, Severity, Source};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
    Ja,
}

impl Lang {
    /// Chinese or Japanese: CJK punctuation (「」、：) and the CJK UI font.
    pub fn cjk(self) -> bool {
        self != Lang::En
    }
}

/// Picks zh / en like cbx-manager's `tr(zh, en)`; Japanese comes from [`crate::ja`], keyed
/// by the Chinese, with English where a string has no translation.
pub fn tr(lang: Lang, zh: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
        Lang::Ja => crate::ja::get(zh).unwrap_or(en),
    }
}

/// `ups.status` flags in words (Japanese through [`crate::ja`]).
pub fn ups_words(status: &str, l: Lang) -> Vec<String> {
    match l {
        Lang::Ja => nlm_core::ups::status_words(status, true)
            .into_iter()
            .zip(nlm_core::ups::status_words(status, false))
            .map(|(zh, en)| crate::ja::get(&zh).map(str::to_string).unwrap_or(en))
            .collect(),
        _ => nlm_core::ups::status_words(status, l == Lang::Zh),
    }
}

pub fn source_label(lang: Lang, s: Source) -> &'static str {
    match s {
        Source::Smtp => "SMTP",
        Source::Syslog => "Syslog",
        Source::Snmp => "SNMP",
        Source::Webhook => "Webhook",
        Source::Nut => "UPS",
        Source::Nas => "NAS",
        Source::System => tr(lang, "系統", "System"),
    }
}

pub fn tooltip(lang: Lang, connected: bool, unread: i64) -> String {
    match (connected, lang) {
        (false, Lang::Zh) => "NasLanManager\n未連線到服務".into(),
        (false, Lang::En) => "NasLanManager\nService not reachable".into(),
        (false, Lang::Ja) => "NasLanManager\nサービスに接続できません".into(),
        (true, Lang::Zh) => format!("NasLanManager\n未讀 {unread} 則"),
        (true, Lang::En) => format!("NasLanManager\n{unread} unread"),
        (true, Lang::Ja) => format!("NasLanManager\n未読 {unread} 件"),
    }
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters other than tab / newline are invalid in XML 1.0.
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Toast XML for one notification. Below warning the toast is silent.
pub fn toast_xml(lang: Lang, n: &Notification) -> String {
    let title = escape_xml(&clip(&n.title, 120));
    let body = escape_xml(&clip(n.body.trim(), 300));
    let attribution = escape_xml(&format!("{} · {}", source_label(lang, n.source), clip(&n.origin, 60)));
    let audio = if n.severity < Severity::Warning {
        r#"<audio silent="true"/>"#
    } else {
        ""
    };
    format!(
        concat!(
            r#"<toast launch="nlm:notification:{id}">"#,
            r#"<visual><binding template="ToastGeneric">"#,
            "<text>{title}</text><text>{body}</text>",
            r#"<text placement="attribution">{attr}</text>"#,
            "</binding></visual>{audio}</toast>"
        ),
        id = n.id,
        title = title,
        body = body,
        attr = attribution,
        audio = audio
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::notification::Folder;

    fn n(title: &str, sev: Severity) -> Notification {
        Notification {
            id: 7,
            received_at: 0,
            source: Source::Smtp,
            origin: "192.168.137.92".into(),
            severity: sev,
            title: title.into(),
            body: "line1\nline2\u{1}".into(),
            body_cut: false,
            tags: vec![],
            folder: Folder::Inbox,
            read: false,
            pinned: false,
            read_at: None,
            archived_at: None,
            dedupe_key: None,
        }
    }

    #[test]
    fn toast_is_escaped_and_silent_below_warning() {
        let x = toast_xml(Lang::Zh, &n("Disk <3> & \"SMART\"", Severity::Info));
        assert!(x.contains("Disk &lt;3&gt; &amp; &quot;SMART&quot;"));
        assert!(x.contains(r#"<audio silent="true"/>"#));
        assert!(!x.contains('\u{1}'));
        assert!(x.contains("SMTP · 192.168.137.92"));
        let w = toast_xml(Lang::En, &n("x", Severity::Error));
        assert!(!w.contains("audio"));
    }

    #[test]
    fn long_text_is_clipped() {
        let mut v = n("t", Severity::Info);
        v.body = "字".repeat(1000);
        let x = toast_xml(Lang::Zh, &v);
        assert!(x.chars().filter(|c| *c == '字').count() == 300);
    }
}
