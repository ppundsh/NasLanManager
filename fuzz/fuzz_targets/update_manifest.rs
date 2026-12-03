#![no_main]
use libfuzzer_sys::fuzz_target;
// The release manifest from GitHub (or whoever answers in its place).
fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = nlm_core::update_core::parse_manifest(&text);
    if let Ok((_, m)) = nlm_core::update::info_from_manifest(&text, "0.1.0") {
        let _ = nlm_core::update::verify_installer(data, &m);
    }
});
