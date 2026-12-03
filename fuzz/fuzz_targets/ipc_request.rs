#![no_main]
use libfuzzer_sys::fuzz_target;
// A frame body on the named pipe (any interactive user can send these).
fuzz_target!(|data: &[u8]| {
    if let Ok(f) = serde_json::from_slice::<nlm_ipc::ClientFrame>(data) {
        let _ = f.body.requires_admin();
        let _ = f.body.grantable();
    }
});
