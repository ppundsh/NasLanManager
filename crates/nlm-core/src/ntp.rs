//! NTP server packets (RFC 5905, versions 1–4): only client requests (mode 3) get an answer
//! (mode 4), always 48 bytes, so the server never answers with more than it received.
//! Control (mode 6) and private (mode 7, "monlist") packets are never answered: they are the
//! ones used for amplification attacks.

use std::time::Duration;

/// Seconds from 1900-01-01 (NTP era 0) to 1970-01-01.
const UNIX_TO_NTP: u64 = 2_208_988_800;
pub const PACKET_LEN: usize = 48;
/// Longest request accepted: the header plus an optional key id and MAC (20 bytes for
/// MD5/SHA-1 keys); the MAC is not checked and the answer has none.
pub const MAX_REQUEST: usize = 68;
pub const REFID: [u8; 4] = *b"LOCL";
/// About 1 µs.
const PRECISION: i8 = -20;

/// 64-bit NTP timestamp of a time since the Unix epoch (era 0 wraps in 2036: only the low
/// 32 bits of the seconds are sent, as RFC 5905 does).
pub fn timestamp(since_unix: Duration) -> u64 {
    let secs = (since_unix.as_secs() + UNIX_TO_NTP) & 0xffff_ffff;
    let frac = ((since_unix.subsec_nanos() as u64) << 32) / 1_000_000_000;
    (secs << 32) | frac
}

/// Back to a time since the Unix epoch, for timestamps in 1968–2104 (era 0 and 1); None for
/// a time before 1970 (only a broken or hostile server sends one).
pub fn unix(ts: u64) -> Option<Duration> {
    let secs = ts >> 32;
    // Before 1968-01-20 (top bit clear and small): era 1 (after 2036-02-07).
    let secs = if secs & 0x8000_0000 == 0 {
        secs + (1 << 32)
    } else {
        secs
    };
    let nanos = ((ts & 0xffff_ffff) * 1_000_000_000) >> 32;
    Some(Duration::new(secs.checked_sub(UNIX_TO_NTP)?, nanos as u32))
}

/// Why a packet got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ignored {
    /// Shorter than 48 bytes or longer than [`MAX_REQUEST`].
    Length,
    /// Version 0 or above 4.
    Version,
    /// Anything but a client request (mode 3); `6`/`7` are control/private.
    Mode(u8),
}

/// Whether this PC's clock is synchronised, as Windows Time reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Clock {
    /// Synchronised from a source at `stratum` (we answer one below it).
    Synced { stratum: u8 },
    /// Not synchronised, or not known: answers carry the alarm (leap indicator 3,
    /// stratum 16) so clients do not take this time.
    #[default]
    Unsynced,
}

/// Reads `w32tm /query /status`. Its first two lines are the leap indicator and the stratum
/// in every display language (the labels are translated, the order is not), so they are
/// read by position. Anything unexpected counts as not synchronised.
pub fn clock_from_w32tm(text: &str) -> Clock {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut number = || -> Option<u8> {
        let line = lines.next()?;
        let (_, value) = line.split_once([':', '\u{FF1A}'])?;
        let digits: String = value.trim_start().chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    match (number(), number()) {
        (Some(0..=2), Some(stratum @ 1..=15)) => Clock::Synced { stratum },
        _ => Clock::Unsynced,
    }
}

/// How long after Windows Time last synchronised this PC still counts as synchronised
/// (Windows 11 synchronises every few hours; a PC clock drifts about a second a day).
pub const SYNC_FRESH_SECS: i64 = 2 * 86_400;

/// The newest Time-Service event (`wevtutil qe System /f:xml`, IDs 35, 37, 36, 47, 129,
/// 134) at `now` (Unix seconds): used while Windows Time is stopped between its on-demand
/// synchronisations.
pub fn clock_from_event(xml: &str, now: i64) -> Clock {
    let tag = |open: &str, close: &str| -> Option<&str> {
        let start = xml.find(open)? + open.len();
        let len = xml[start..].find(close)?;
        Some(&xml[start..start + len])
    };
    let Some(id) = tag("<EventID>", "</EventID>").and_then(|v| v.trim().parse::<u32>().ok()) else {
        return Clock::Unsynced;
    };
    let Some(at) = tag("<TimeCreated SystemTime='", "'").and_then(unix_from_iso) else {
        return Clock::Unsynced;
    };
    if !matches!(id, 35 | 37) || at > now + 300 || now - at > SYNC_FRESH_SECS {
        return Clock::Unsynced;
    }
    // CurrentStratumNumber is this PC's stratum: its source is one closer.
    match tag("<Data Name='CurrentStratumNumber'>", "</Data>").map(|v| v.trim().parse::<u8>()) {
        Some(Ok(own @ 2..=15)) => Clock::Synced { stratum: own - 1 },
        Some(_) => Clock::Unsynced,
        None => Clock::Synced { stratum: 2 },
    }
}

/// "YYYY-MM-DDTHH:MM:SS[.fraction]Z" (UTC) as Unix seconds.
pub fn unix_from_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    if *b.last()? != b'Z' || !(b[19] == b'Z' || b[19] == b'.') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes().all(|c| c.is_ascii_digit()).then(|| t.parse().ok())?
    };
    if b.len() > 20 && !s[20..s.len() - 1].bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se)
}

/// The answer to `req`, received at `received` and sent at `transmit` (both since the Unix
/// epoch), for this PC's `clock`.
pub fn respond(req: &[u8], received: Duration, transmit: Duration, clock: Clock) -> Result<[u8; PACKET_LEN], Ignored> {
    if req.len() < PACKET_LEN || req.len() > MAX_REQUEST {
        return Err(Ignored::Length);
    }
    let version = (req[0] >> 3) & 7;
    if !(1..=4).contains(&version) {
        return Err(Ignored::Version);
    }
    let mode = req[0] & 7;
    if mode != 3 {
        return Err(Ignored::Mode(mode));
    }
    let mut r = [0u8; PACKET_LEN];
    // Leap indicator (0, or 3 = alarm), the client's version, mode 4 (server).
    let (leap, stratum) = match clock {
        Clock::Synced { stratum } => (0u8, stratum.saturating_add(1).min(15)),
        Clock::Unsynced => (3, 16),
    };
    r[0] = (leap << 6) | (version << 3) | 4;
    r[1] = stratum;
    r[2] = req[2]; // poll: as asked
    r[3] = PRECISION as u8;
    // Root delay 0; root dispersion about 10 ms (16.16 fixed point).
    r[8..12].copy_from_slice(&655u32.to_be_bytes());
    r[12..16].copy_from_slice(&REFID);
    let recv = timestamp(received);
    if clock != Clock::Unsynced {
        r[16..24].copy_from_slice(&recv.to_be_bytes()); // reference: last "set" = now
    }
    r[24..32].copy_from_slice(&req[40..48]); // originate = the client's transmit
    r[32..40].copy_from_slice(&recv.to_be_bytes());
    r[40..48].copy_from_slice(&timestamp(transmit).to_be_bytes());
    Ok(r)
}

/// A client request (version 4) sent at `now`, for testing a server.
pub fn request(now: Duration) -> [u8; PACKET_LEN] {
    let mut r = [0u8; PACKET_LEN];
    r[0] = (4 << 3) | 3;
    r[2] = 6;
    r[40..48].copy_from_slice(&timestamp(now).to_be_bytes());
    r
}

/// What a server's answer says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reply {
    /// 3: the server says its clock is not synchronised.
    pub leap: u8,
    pub stratum: u8,
    pub refid: [u8; 4],
    /// Server clock minus ours, seconds.
    pub offset: f64,
    /// Round trip, seconds.
    pub delay: f64,
}

/// Checks a server's answer to `sent` (from [`request`]) that arrived at `arrived`.
pub fn read_reply(reply: &[u8], sent: &[u8; PACKET_LEN], arrived: Duration) -> Option<Reply> {
    if reply.len() < PACKET_LEN || reply[0] & 7 != 4 || reply[24..32] != sent[40..48] {
        return None;
    }
    let ts = |at: usize| u64::from_be_bytes(reply[at..at + 8].try_into().unwrap());
    let secs = |d: Duration| d.as_secs_f64();
    let t1 = secs(unix(u64::from_be_bytes(sent[40..48].try_into().unwrap()))?);
    let t2 = secs(unix(ts(32))?);
    let t3 = secs(unix(ts(40))?);
    let t4 = secs(arrived);
    Some(Reply {
        leap: reply[0] >> 6,
        stratum: reply[1],
        refid: reply[12..16].try_into().unwrap(),
        offset: ((t2 - t1) + (t3 - t4)) / 2.0,
        delay: (t4 - t1) - (t3 - t2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::new(1_797_210_259, 250_000_000);
    const SYNCED: Clock = Clock::Synced { stratum: 2 };

    /// The PC clock is not synchronised (Windows Time stopped, no source, local CMOS
    /// clock): the answer says so (leap indicator 3, stratum 16) and clients do not set
    /// their clocks from it.
    #[test]
    fn unsynchronised_clock_is_announced() {
        let r = respond(&request(T), T, T, Clock::Unsynced).unwrap();
        assert_eq!(r[0] >> 6, 3, "alarm");
        assert_eq!(r[1], 16);
        assert_eq!(&r[16..24], &[0; 8], "no reference time");
        let r = respond(&request(T), T, T, Clock::Synced { stratum: 4 }).unwrap();
        assert_eq!((r[0] >> 6, r[1]), (0, 5));
        // Never above 15 while synchronised.
        let r = respond(&request(T), T, T, Clock::Synced { stratum: 15 }).unwrap();
        assert_eq!(r[1], 15);
    }

    /// Windows Time starts on demand, synchronises and stops again (Windows 11 with "Set
    /// time automatically"): while it is stopped, the newest Time-Service event in the
    /// System log tells when it last synchronised. 35/37 (source chosen, valid data) within
    /// [`SYNC_FRESH_SECS`] count as synchronised; a newer failure (36, 47, 129, 134) or an
    /// old event does not.
    #[test]
    fn windows_time_event_log() {
        let ev = |id: u32, at: &str, stratum: Option<u8>| {
            format!(
                "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System>\
                 <Provider Name='Microsoft-Windows-Time-Service'/><EventID>{id}</EventID>\
                 <TimeCreated SystemTime='{at}'/></System><EventData>\
                 <Data Name='TimeSource'>tock.stdtime.gov.tw,0x9 (ntp.m|0x9|0.0.0.0:123-&gt;211.22.103.157:123)</Data>{}\
                 </EventData></Event>",
                stratum.map(|s| format!("<Data Name='CurrentStratumNumber'>{s}</Data>")).unwrap_or_default()
            )
        };
        // 2026-12-16T20:19:42Z
        let at = 1_797_452_382;
        assert_eq!(unix_from_iso("2026-12-16T20:19:42.7232762Z"), Some(at));
        assert_eq!(unix_from_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_from_iso("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        for bad in [
            "",
            "2026-13-01T00:00:00Z",
            "2026-12-16 20:19:42",
            "x",
            "2026-12-16T20:19:42",
        ] {
            assert_eq!(unix_from_iso(bad), None, "{bad}");
        }
        let xml = ev(35, "2026-12-16T20:19:42.7232762Z", Some(3));
        // This PC is at stratum 3: its source at 2, our answers at 3.
        assert_eq!(clock_from_event(&xml, at + 600), Clock::Synced { stratum: 2 });
        assert_eq!(
            clock_from_event(&ev(37, "2026-12-16T20:19:42Z", None), at + 600),
            Clock::Synced { stratum: 2 }
        );
        assert_eq!(
            clock_from_event(&xml, at + SYNC_FRESH_SECS + 1),
            Clock::Unsynced,
            "too old"
        );
        assert_eq!(clock_from_event(&xml, at - 7200), Clock::Unsynced, "from the future");
        for id in [36, 47, 129, 134] {
            assert_eq!(
                clock_from_event(&ev(id, "2026-12-16T20:19:42Z", None), at + 60),
                Clock::Unsynced
            );
        }
        assert_eq!(
            clock_from_event(&ev(35, "2026-12-16T20:19:42Z", Some(16)), at + 60),
            Clock::Unsynced
        );
        for junk in [
            "",
            "<Event/>",
            "<EventID>35</EventID>",
            "\u{0}<EventID>35</EventID><TimeCreated SystemTime='",
        ] {
            assert_eq!(clock_from_event(junk, at), Clock::Unsynced, "{junk:?}");
        }
    }

    /// `w32tm /query /status`: the first two lines are the leap indicator and the stratum,
    /// in every display language; anything else counts as not synchronised.
    #[test]
    fn windows_time_status() {
        let en = "Leap Indicator: 0(no warning)\r\nStratum: 4 (secondary reference - syncd by (S)NTP)\r\n\
                  Precision: -23 (119.209ns per tick)\r\nRoot Delay: 0.0312500s\r\n\
                  ReferenceId: 0x14650FEB (source IP:  20.101.15.235)\r\n\
                  Last Successful Sync Time: 12/17/2026 9:01:22 AM\r\nSource: time.windows.com,0x9\r\n";
        assert_eq!(clock_from_w32tm(en), Clock::Synced { stratum: 4 });
        let zh = "躍進指示器: 0(無警告)\r\n層級: 3 (次要參照 - 已由 (S)NTP 同步)\r\n精確度: -23\r\n";
        assert_eq!(clock_from_w32tm(zh), Clock::Synced { stratum: 3 });
        // Full-width colon.
        assert_eq!(
            clock_from_w32tm("躍進指示器：0\n層級：2\n"),
            Clock::Synced { stratum: 2 }
        );
        let cmos = "Leap Indicator: 3(not synchronized)\r\nStratum: 0 (unspecified)\r\nSource: Local CMOS Clock\r\n";
        assert_eq!(clock_from_w32tm(cmos), Clock::Unsynced);
        assert_eq!(clock_from_w32tm("Leap Indicator: 0\nStratum: 16\n"), Clock::Unsynced);
        for junk in [
            "",
            "The service has not been started. (0x80070426)",
            "a:\nb:",
            "x: 0\n",
            "\u{0}\u{ff}:",
        ] {
            assert_eq!(clock_from_w32tm(junk), Clock::Unsynced, "{junk:?}");
        }
    }

    #[test]
    fn timestamps_round_trip() {
        let ts = timestamp(T);
        assert_eq!(ts >> 32, 1_797_210_259 + UNIX_TO_NTP);
        assert_eq!(ts & 0xffff_ffff, 1 << 30); // .25 s
        assert_eq!(unix(ts), Some(T));
        // After the era rollover in 2036.
        let later = Duration::from_secs(2_200_000_000);
        assert_eq!(unix(timestamp(later)), Some(later));
        // 1968–1970: not representable, and no panic (a hostile server's reply).
        assert_eq!(unix(0x8000_0000_0000_0000), None);
        assert_eq!(unix((UNIX_TO_NTP - 1) << 32), None);
    }

    /// A client asks, the server answers: same version, mode 4, the client's transmit time
    /// as originate, and the client computes our clock.
    #[test]
    fn answers_a_client() {
        let req = request(T);
        let got = respond(&req, T + Duration::from_millis(1), T + Duration::from_millis(2), SYNCED).unwrap();
        assert_eq!(got[0], (4 << 3) | 4);
        assert_eq!(got[1], 3, "one below the PC's source");
        assert_eq!(&got[12..16], b"LOCL");
        assert_eq!(got[24..32], req[40..48]);
        let r = read_reply(&got, &req, T + Duration::from_millis(3)).unwrap();
        assert!(r.offset.abs() < 1e-6, "{r:?}");
        assert!((r.delay - 0.002).abs() < 1e-6, "{r:?}");
        // NTPv3 clients get a v3 answer.
        let mut v3 = req;
        v3[0] = (3 << 3) | 3;
        assert_eq!(respond(&v3, T, T, SYNCED).unwrap()[0], (3 << 3) | 4);
        // An answer to another request is not ours.
        assert_eq!(read_reply(&got, &request(T + Duration::from_secs(1)), T), None);
    }

    /// Never an answer to control/private packets (amplification), to servers or
    /// broadcasts, to unknown versions, or to the wrong length; never more than 48 bytes.
    #[test]
    fn ignores_everything_but_client_requests() {
        let mut p = request(T);
        for mode in [0u8, 1, 2, 4, 5, 6, 7] {
            p[0] = (4 << 3) | mode;
            assert_eq!(respond(&p, T, T, SYNCED), Err(Ignored::Mode(mode)));
        }
        for v in [0u8, 5, 6, 7] {
            p[0] = (v << 3) | 3;
            assert_eq!(respond(&p, T, T, SYNCED), Err(Ignored::Version));
        }
        assert_eq!(respond(&[0x23; 47], T, T, SYNCED), Err(Ignored::Length));
        assert_eq!(respond(&[0x23; MAX_REQUEST + 1], T, T, SYNCED), Err(Ignored::Length));
        assert_eq!(respond(&[], T, T, SYNCED), Err(Ignored::Length));
        // With a MAC: answered, still 48 bytes.
        let mut mac = vec![0u8; MAX_REQUEST];
        mac[..PACKET_LEN].copy_from_slice(&request(T));
        assert_eq!(respond(&mac, T, T, SYNCED).unwrap().len(), PACKET_LEN);
    }

    /// Any bytes: no panic, and an answer only to a mode-3 packet of a valid size.
    #[test]
    fn arbitrary_bytes() {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let started = std::time::Instant::now();
        for i in 0..20_000 {
            let len = i % 80;
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            if let Ok(r) = respond(&bytes, T, T, SYNCED) {
                assert!((PACKET_LEN..=MAX_REQUEST).contains(&len));
                assert_eq!(bytes[0] & 7, 3);
                assert_eq!(r[0] & 7, 4);
            }
            let _ = read_reply(&bytes, &request(T), T);
        }
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
