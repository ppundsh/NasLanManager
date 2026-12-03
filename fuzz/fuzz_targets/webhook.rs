#![no_main]
use libfuzzer_sys::fuzz_target;
use nlm_service::webhook::{
    offered_tokens, parse_head, parse_pairs, percent_decode, route, to_notification, token_ok, Request, Route,
};
// An HTTP request to the webhook receiver: head, then body (as read_request builds it).
fuzz_target!(|data: &[u8]| {
    let split = data.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(data.len());
    let Ok((method, target, headers, _len)) = parse_head(&data[..split]) else { return };
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, parse_pairs(q)),
        None => (target.as_str(), Vec::new()),
    };
    let req = Request {
        method,
        path: percent_decode(path, false),
        query,
        headers,
        body: data.get(split + 4..).unwrap_or(&[]).to_vec(),
    };
    let _ = offered_tokens(&req);
    let _ = token_ok(&req, b"0123456789abcdef0123");
    if let Ok(Route::Publish(k, p)) = route(&req) {
        let _ = to_notification(k, &p, "192.168.137.92".parse().unwrap(), 0).clamp();
    }
});
