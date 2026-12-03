#![no_main]
use libfuzzer_sys::fuzz_target;
use nlm_core::config::{DhcpConfig, Reservation};
use nlm_dhcp::pool::Pool;
use nlm_dhcp::server::{process_datagram, ServerParams};
use std::net::Ipv4Addr;
// A datagram on UDP 67 from the direct link, whitelist on and off.
fuzz_target!(|data: &[u8]| {
    for whitelist in [true, false] {
        let mut cfg = DhcpConfig::default();
        cfg.whitelist_only = whitelist;
        cfg.reservations.push(Reservation {
            mac: "00-08-9B-12-34-56".into(),
            ip: Ipv4Addr::new(192, 168, 137, 92),
            label: "NAS".into(),
        });
        let Ok(mut pool) = Pool::new(&cfg, Ipv4Addr::new(192, 168, 137, 1), 24) else { return };
        let params = ServerParams {
            routers: vec![Ipv4Addr::new(192, 168, 137, 1)],
            dns: vec![Ipv4Addr::new(1, 1, 1, 1)],
        };
        for chunk in data.split(|b| *b == 0xA5) {
            let _ = process_datagram(&mut pool, &params, chunk, 100);
        }
    }
});
