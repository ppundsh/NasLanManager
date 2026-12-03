#![no_main]
use libfuzzer_sys::fuzz_target;
// The first bytes of a TLS connection, read before the handshake.
fuzz_target!(|data: &[u8]| {
    if let Some(h) = nlm_service::tls::Hello::parse(data) {
        let _ = h.modern();
        let _ = h.summary();
    }
});
