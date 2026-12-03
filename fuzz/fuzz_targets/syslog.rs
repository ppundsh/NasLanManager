#![no_main]
use libfuzzer_sys::fuzz_target;
// A UDP datagram / TCP frame from a syslog sender.
fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let m = nlm_service::syslog::parse(&text);
    let _ = nlm_service::syslog::to_notification(&m, "192.168.137.92", 0).clamp();
});
