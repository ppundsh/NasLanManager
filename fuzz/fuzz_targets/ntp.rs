#![no_main]
use libfuzzer_sys::fuzz_target;
use std::time::Duration;
// A datagram on the time server's port: an answer only to a client request, never longer
// than 48 bytes (no amplification); reading any bytes as a reply never panics.
fuzz_target!(|data: &[u8]| {
    let t = Duration::new(1_797_210_259, 123);
    if let Ok(r) = nlm_core::ntp::respond(data, t, t, nlm_core::ntp::Clock::Synced { stratum: 2 }) {
        assert!(r.len() <= data.len());
        assert_eq!(data[0] & 7, 3);
    }
    let _ = nlm_core::ntp::read_reply(data, &nlm_core::ntp::request(t), t);
});
