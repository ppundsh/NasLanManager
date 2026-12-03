#![no_main]
use libfuzzer_sys::fuzz_target;
use nlm_smtp::{Limits, Policy, Session};
// A whole SMTP conversation: lines split like the transport does.
fuzz_target!(|data: &[u8]| {
    let policy = Policy {
        credentials: if data.first().is_some_and(|b| b & 1 == 1) {
            Some(("nas".into(), "secret".into()))
        } else {
            None
        },
        starttls: data.get(1).is_some_and(|b| b & 1 == 1),
        require_tls: false,
        tls_active: false,
    };
    let limits = Limits {
        max_message: 4096,
        max_recipients: 5,
        max_messages: 5,
    };
    let mut s = Session::new("pc", limits, policy);
    for raw in data.split(|b| *b == b'\n') {
        let crlf = raw.last() == Some(&b'\r');
        let line = if crlf { &raw[..raw.len() - 1] } else { raw };
        let out = s.line(line, crlf);
        if let Some(env) = out.message {
            let _ = nlm_smtp::to_notification(&env, "192.168.137.92", 0).clamp();
        }
        if out.starttls {
            s.tls_started();
        }
        if out.close {
            break;
        }
    }
});
