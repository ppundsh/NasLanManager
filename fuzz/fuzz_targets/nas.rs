#![no_main]
use libfuzzer_sys::fuzz_target;
use nlm_service::nas::*;
// XML answers of the QNAP CGI (a hijacked NAS controls them).
fuzz_target!(|data: &[u8]| {
    let x = String::from_utf8_lossy(data);
    let _ = leaves(&x);
    let _ = tag(&x, "authSid");
    let _ = blocks(&x, "entry");
    let _ = parse_sysinfo(&x);
    let _ = parse_disks(&x);
    let _ = parse_volumes(&x);
    let _ = parse_firmware("f", &x);
    let _ = parse_network(&x);
    let _ = parse_section("s", &x);
});
