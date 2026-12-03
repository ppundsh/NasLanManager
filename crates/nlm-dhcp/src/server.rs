//! Turns one client message into the server reply. Socket handling (bind to the selected
//! adapter's IP:67, broadcast replies out of that adapter) is the caller's job.

use crate::pool::Pool;
use dhcproto::v4::{DhcpOption, Flags, Message, MessageType, Opcode, OptionCode};
use std::net::Ipv4Addr;

/// Options handed out besides address, mask and lease time.
#[derive(Debug, Clone, Default)]
pub struct ServerParams {
    /// Router option (3). Only set in the WinNAT mode; empty = NAS gets no default route.
    pub routers: Vec<Ipv4Addr>,
    /// DNS option (6). Only set in the WinNAT mode.
    pub dns: Vec<Ipv4Addr>,
}

/// Formats the client hardware address as "aa:bb:cc:dd:ee:ff". None for non-Ethernet.
pub fn client_mac(msg: &Message) -> Option<String> {
    let ch = msg.chaddr();
    if msg.hlen() != 6 || ch.len() < 6 {
        return None;
    }
    Some(ch[..6].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"))
}

fn requested_ip(msg: &Message) -> Option<Ipv4Addr> {
    match msg.opts().get(OptionCode::RequestedIpAddress) {
        Some(DhcpOption::RequestedIpAddress(ip)) => Some(*ip),
        _ => None,
    }
}

fn server_id(msg: &Message) -> Option<Ipv4Addr> {
    match msg.opts().get(OptionCode::ServerIdentifier) {
        Some(DhcpOption::ServerIdentifier(ip)) => Some(*ip),
        _ => None,
    }
}

fn reply(req: &Message, kind: MessageType, yiaddr: Ipv4Addr, pool: &Pool, params: &ServerParams) -> Message {
    let mut m = Message::new_with_id(
        req.xid(),
        req.ciaddr(),
        yiaddr,
        Ipv4Addr::UNSPECIFIED,
        req.giaddr(),
        req.chaddr(),
    );
    m.set_opcode(Opcode::BootReply);
    // Always ask for broadcast delivery: the client has no address yet and we do not
    // write ARP entries (CLAUDE.md §5).
    m.set_flags(Flags::default().set_broadcast());
    let o = m.opts_mut();
    o.insert(DhcpOption::MessageType(kind));
    o.insert(DhcpOption::ServerIdentifier(pool.host()));
    if kind != MessageType::Nak {
        let lease = pool.lease_secs();
        o.insert(DhcpOption::SubnetMask(pool.subnet_mask()));
        o.insert(DhcpOption::AddressLeaseTime(lease));
        o.insert(DhcpOption::Renewal(lease / 2));
        o.insert(DhcpOption::Rebinding(lease / 8 * 7));
        if !params.routers.is_empty() {
            o.insert(DhcpOption::Router(params.routers.clone()));
        }
        if !params.dns.is_empty() {
            o.insert(DhcpOption::DomainNameServer(params.dns.clone()));
        }
    }
    m
}

/// Handles one decoded client message. Returns the reply to broadcast, if any.
pub fn handle(msg: &Message, pool: &mut Pool, params: &ServerParams, now: u64) -> Option<Message> {
    if msg.opcode() != Opcode::BootRequest {
        return None;
    }
    let mac = client_mac(msg)?;
    // Relayed requests are not expected on a direct cable; ignore them.
    if !msg.giaddr().is_unspecified() {
        return None;
    }
    match msg.opts().msg_type()? {
        MessageType::Discover => {
            let ip = pool.offer(&mac, requested_ip(msg), now)?;
            Some(reply(msg, MessageType::Offer, ip, pool, params))
        }
        MessageType::Request => {
            if let Some(sid) = server_id(msg) {
                if sid != pool.host() {
                    // The client chose another server: drop our offer.
                    if let Some(ip) = requested_ip(msg) {
                        pool.release(&mac, ip);
                    }
                    return None;
                }
            }
            // SELECTING / INIT-REBOOT carry option 50; RENEWING / REBINDING use ciaddr.
            let ip = requested_ip(msg).or_else(|| Some(msg.ciaddr()).filter(|ip| !ip.is_unspecified()))?;
            if !pool.is_allowed(&mac) {
                return None;
            }
            match pool.request(&mac, ip, now) {
                Ok(lease) => Some(reply(msg, MessageType::Ack, lease.ip, pool, params)),
                Err(crate::pool::Nak) => Some(reply(msg, MessageType::Nak, Ipv4Addr::UNSPECIFIED, pool, params)),
            }
        }
        MessageType::Release => {
            pool.release(&mac, msg.ciaddr());
            None
        }
        MessageType::Decline => {
            if let Some(ip) = requested_ip(msg) {
                pool.decline(&mac, ip, now);
            }
            None
        }
        MessageType::Inform => {
            let ip = msg.ciaddr();
            if ip.is_unspecified() || !pool.is_allowed(&mac) {
                return None;
            }
            let mut m = reply(msg, MessageType::Ack, Ipv4Addr::UNSPECIFIED, pool, params);
            m.opts_mut().remove(OptionCode::AddressLeaseTime);
            m.opts_mut().remove(OptionCode::Renewal);
            m.opts_mut().remove(OptionCode::Rebinding);
            Some(m)
        }
        _ => None,
    }
}

/// Result of one received datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Human-readable log line(s).
    pub log: String,
    /// Encoded reply to broadcast, if any.
    pub reply: Option<Vec<u8>>,
    /// Client MAC, when the datagram was a DHCP request.
    pub client: Option<String>,
    /// A client asked another server (its identifier): a second DHCP server on the link.
    pub foreign_server: Option<Ipv4Addr>,
}

/// Decodes one datagram, lets [`handle`] answer it and encodes the reply.
pub fn process_datagram(pool: &mut Pool, params: &ServerParams, data: &[u8], now: u64) -> Outcome {
    use dhcproto::{Decodable, Decoder, Encodable, Encoder};
    let msg = match Message::decode(&mut Decoder::new(data)) {
        Ok(m) => m,
        Err(e) => {
            return Outcome {
                foreign_server: None,
                log: format!("<- {} bytes, not DHCP ({e})", data.len()),
                reply: None,
                client: None,
            }
        }
    };
    let kind = msg
        .opts()
        .msg_type()
        .map(|t| format!("{t:?}").to_uppercase())
        .unwrap_or_else(|| "?".into());
    let mac = client_mac(&msg);
    // REQUEST naming a server that is not this one (DHCP spoofing / a second server).
    let foreign = match (msg.opts().msg_type(), server_id(&msg)) {
        (Some(MessageType::Request), Some(id)) if id != pool.host() && !id.is_unspecified() => Some(id),
        _ => None,
    };
    let shown = mac.clone().unwrap_or_else(|| "?".into());
    let mut log = format!("<- {kind} from {shown} xid {:08x}", msg.xid());
    if !msg.ciaddr().is_unspecified() {
        log.push_str(&format!(" ciaddr {}", msg.ciaddr()));
    }
    let Some(reply) = handle(&msg, pool, params, now) else {
        log.push_str(if pool.is_allowed(&shown) {
            "  (no reply)"
        } else {
            "  (not on the allow list: ignored)"
        });
        return Outcome {
            foreign_server: foreign,
            log,
            reply: None,
            client: mac,
        };
    };
    let rk = reply.opts().msg_type().unwrap_or(MessageType::Unknown(0));
    log.push_str(&format!("\n-> {} {}", format!("{rk:?}").to_uppercase(), reply.yiaddr()));
    let mut buf = Vec::new();
    if let Err(e) = reply.encode(&mut Encoder::new(&mut buf)) {
        log.push_str(&format!("  encode failed: {e}"));
        return Outcome {
            foreign_server: foreign,
            log,
            reply: None,
            client: mac,
        };
    }
    Outcome {
        foreign_server: foreign,
        log,
        reply: Some(buf),
        client: mac,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dhcproto::{Decodable, Decoder, Encodable, Encoder};
    use nlm_core::config::{DhcpConfig, Reservation};

    const MAC: [u8; 6] = [0x00, 0x08, 0x9b, 0x11, 0x22, 0x33];

    /// A REQUEST naming another server reveals a second DHCP server (spoofing).
    #[test]
    fn requests_to_another_server_are_noticed() {
        let cfg = DhcpConfig {
            whitelist_only: false,
            ..Default::default()
        };
        let mut pool = Pool::new(&cfg, Ipv4Addr::new(10, 77, 0, 1), 24).unwrap();
        let mut m = Message::new(
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            &MAC,
        );
        m.opts_mut().insert(DhcpOption::MessageType(MessageType::Request));
        m.opts_mut()
            .insert(DhcpOption::ServerIdentifier(Ipv4Addr::new(10, 77, 0, 254)));
        m.opts_mut()
            .insert(DhcpOption::RequestedIpAddress(Ipv4Addr::new(10, 77, 0, 77)));
        let mut buf = Vec::new();
        m.encode(&mut Encoder::new(&mut buf)).unwrap();
        let o = process_datagram(&mut pool, &ServerParams::default(), &buf, 10);
        assert_eq!(o.foreign_server, Some(Ipv4Addr::new(10, 77, 0, 254)));
        m.opts_mut()
            .insert(DhcpOption::ServerIdentifier(Ipv4Addr::new(10, 77, 0, 1)));
        let mut buf = Vec::new();
        m.encode(&mut Encoder::new(&mut buf)).unwrap();
        assert_eq!(
            process_datagram(&mut pool, &ServerParams::default(), &buf, 10).foreign_server,
            None
        );
    }

    fn pool() -> Pool {
        let cfg = DhcpConfig {
            reservations: vec![Reservation {
                mac: "00:08:9b:11:22:33".into(),
                ip: Ipv4Addr::new(10, 77, 0, 92),
                label: "QNAP".into(),
            }],
            ..Default::default()
        };
        Pool::new(&cfg, Ipv4Addr::new(10, 77, 0, 1), 24).unwrap()
    }

    fn client(kind: MessageType, opts: Vec<DhcpOption>) -> Message {
        let mut m = Message::new_with_id(
            0x1234,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            &MAC,
        );
        m.opts_mut().insert(DhcpOption::MessageType(kind));
        for o in opts {
            m.opts_mut().insert(o);
        }
        // Round-trip through the wire format like the socket loop will.
        let mut buf = Vec::new();
        m.encode(&mut Encoder::new(&mut buf)).unwrap();
        Message::decode(&mut Decoder::new(&buf)).unwrap()
    }

    #[test]
    fn full_dora_for_reserved_nas() {
        let mut p = pool();
        let params = ServerParams::default();
        let offer = handle(&client(MessageType::Discover, vec![]), &mut p, &params, 0).unwrap();
        assert_eq!(offer.opts().msg_type(), Some(MessageType::Offer));
        assert_eq!(offer.yiaddr(), Ipv4Addr::new(10, 77, 0, 92));
        assert!(offer.flags().broadcast());
        assert!(
            offer.opts().get(OptionCode::Router).is_none(),
            "managed-only mode must not hand out a gateway"
        );

        let req = client(
            MessageType::Request,
            vec![
                DhcpOption::RequestedIpAddress(offer.yiaddr()),
                DhcpOption::ServerIdentifier(Ipv4Addr::new(10, 77, 0, 1)),
            ],
        );
        let ack = handle(&req, &mut p, &params, 1).unwrap();
        assert_eq!(ack.opts().msg_type(), Some(MessageType::Ack));
        assert_eq!(ack.yiaddr(), Ipv4Addr::new(10, 77, 0, 92));
    }

    #[test]
    fn nat_mode_hands_out_router_and_dns() {
        let mut p = pool();
        let params = ServerParams {
            routers: vec![Ipv4Addr::new(10, 77, 0, 1)],
            dns: vec![Ipv4Addr::new(1, 1, 1, 1)],
        };
        let offer = handle(&client(MessageType::Discover, vec![]), &mut p, &params, 0).unwrap();
        assert!(
            matches!(offer.opts().get(OptionCode::Router), Some(DhcpOption::Router(r)) if r == &vec![Ipv4Addr::new(10, 77, 0, 1)])
        );
    }

    #[test]
    fn wrong_address_gets_nak_and_other_server_is_ignored() {
        let mut p = pool();
        let params = ServerParams::default();
        let nak = handle(
            &client(
                MessageType::Request,
                vec![DhcpOption::RequestedIpAddress(Ipv4Addr::new(192, 168, 137, 92))],
            ),
            &mut p,
            &params,
            0,
        )
        .unwrap();
        assert_eq!(nak.opts().msg_type(), Some(MessageType::Nak));
        let other = client(
            MessageType::Request,
            vec![
                DhcpOption::RequestedIpAddress(Ipv4Addr::new(10, 77, 0, 92)),
                DhcpOption::ServerIdentifier(Ipv4Addr::new(10, 77, 0, 254)),
            ],
        );
        assert!(handle(&other, &mut p, &params, 0).is_none());
    }

    #[test]
    fn unknown_mac_is_ignored_in_whitelist_mode() {
        let mut p = pool();
        let mut m = Message::new_with_id(
            1,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            &[1, 2, 3, 4, 5, 6],
        );
        m.opts_mut().insert(DhcpOption::MessageType(MessageType::Discover));
        assert!(handle(&m, &mut p, &ServerParams::default(), 0).is_none());
    }
}
