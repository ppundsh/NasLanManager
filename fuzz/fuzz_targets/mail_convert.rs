#![no_main]
use libfuzzer_sys::fuzz_target;
// The body of a mail (headers, MIME, encodings) becoming a notification.
fuzz_target!(|data: &[u8]| {
    let env = nlm_smtp::Envelope {
        helo: "nas".into(),
        user: None,
        mail_from: "nas@x".into(),
        rcpt_to: vec!["pc@x".into()],
        data: data.to_vec(),
        tls: false,
    };
    let _ = nlm_smtp::to_notification(&env, "192.168.137.92", 0).clamp();
    let _ = nlm_smtp::convert::html_to_text(&String::from_utf8_lossy(data));
});
