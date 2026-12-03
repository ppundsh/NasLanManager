#![no_main]
use libfuzzer_sys::fuzz_target;
use nlm_core::usm::{AuthProtocol, PrivProtocol};
use nlm_service::snmp::{inform_ack, parse, receive_v3, to_notification, version, Replay, V3User};
// A UDP datagram on the trap port: v1/v2c and v3 (authenticated + encrypted user).
fuzz_target!(|data: &[u8]| {
    let _ = version(data);
    if let Ok(t) = parse(data) {
        let _ = to_notification(&t, "192.168.137.92".parse().unwrap(), 0).clamp();
    }
    let _ = inform_ack(data);
    let user = V3User {
        user: "nas".into(),
        auth: AuthProtocol::Sha,
        privacy: PrivProtocol::Aes,
        auth_ku: vec![7; 20],
        priv_ku: vec![9; 20],
    };
    let mut r = Replay::default();
    if let Ok(t) = receive_v3(data, &user, &mut r, 1000) {
        let _ = to_notification(&t, "192.168.137.92".parse().unwrap(), 0).clamp();
    }
    let user = V3User {
        privacy: PrivProtocol::Des,
        auth: AuthProtocol::Md5,
        auth_ku: vec![7; 16],
        priv_ku: vec![9; 16],
        ..user
    };
    let _ = receive_v3(data, &user, &mut r, 1000);
});
