#![no_main]
use libfuzzer_sys::fuzz_target;
// HTTP answers to the forwarding / update / NAS client.
fuzz_target!(|data: &[u8]| {
    if let Ok(r) = nlm_service::httpc::parse_response(data) {
        let _ = nlm_service::httpc::check(&r, "x");
    }
    let _ = nlm_service::httpc::parse_url(&String::from_utf8_lossy(data));
});
