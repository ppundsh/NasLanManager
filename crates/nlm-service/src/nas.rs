//! NAS status (M6), QNAP first: logs in to the web interface (QTS CGI API, as used by
//! qnapstats), reads the system information, the disks' SMART health and the volumes every few
//! minutes, and reports changes (a disk no longer healthy, too hot, a volume nearly full, the
//! NAS unreachable) as notifications.

use crate::app::App;
use crate::httpc;
use crate::now;
use log::{debug, info, warn};
use nlm_core::nas::{NasConfig, NasDisk, NasLink, NasSection, NasStatus, NasSystem, NasVolume};
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_ipc::Event;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Notify};

pub const SECRET_PASSWORD: &str = "nas.password";
/// The NAS account name is as sensitive as its password: encrypted store only.
pub const SECRET_USERNAME: &str = "nas.username";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Failed polls before the NAS counts as unreachable.
const LOST_AFTER: u32 = 2;
/// Disks read from one answer (a QNAP has at most a few dozen bays, expansion units included).
const MAX_DISKS: usize = 64;
const MAX_VOLUMES: usize = 128;
/// The longest text and element name taken from an answer, in characters: the whole state
/// goes to every client in one frame.
const MAX_TEXT: usize = 256;
const MAX_NAME: usize = 64;

// ------------------------------------------------------------------------------- XML

/// Contents of the first `<name>…</name>` (or None); CDATA unwrapped, entities decoded, cleaned
/// and at most [`MAX_TEXT`] long.
pub fn tag(xml: &str, name: &str) -> Option<String> {
    first_block(xml, name).map(|b| short(&text(b), MAX_TEXT))
}

/// Control characters are replaced, not removed: what is judged ("Good") must not come of it.
fn short(s: &str, max: usize) -> String {
    let end = s.char_indices().nth(max).map_or(s.len(), |(i, _)| i);
    nlm_nut::parser::clean(&s[..end])
}

/// The first `<name>…</name>` only: stops there (callers that need one element must not
/// scan the rest of a hostile document).
pub fn first_block<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    blocks_max(xml, name, 1).into_iter().next()
}

/// All `<name>…</name>` (also `<name attr="…">`), not nested in each other.
pub fn blocks<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    blocks_max(xml, name, usize::MAX)
}

fn blocks_max<'a>(xml: &'a str, name: &str, max: usize) -> Vec<&'a str> {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while out.len() < max {
        let Some(i) = rest.find(&open) else { break };
        let after = &rest[i + open.len()..];
        // "<name>" or "<name …>", not "<nameOther>".
        if !after.starts_with(['>', ' ', '/', '\t', '\n', '\r']) {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        if after[..gt].ends_with('/') {
            // An empty slice of `xml` (not a literal ""): callers locate results inside `xml`.
            out.push(&after[gt + 1..gt + 1]);
            rest = &after[gt + 1..];
            continue;
        }
        let body = &after[gt + 1..];
        let Some(j) = find_close(body, &close) else { break };
        out.push(&body[..j]);
        rest = &body[j + close.len()..];
    }
    out
}

/// The closing tag, skipping CDATA sections (which may contain anything).
fn find_close(body: &str, close: &str) -> Option<usize> {
    let mut i = 0;
    while i < body.len() {
        let rest = &body[i..];
        if rest.starts_with("<![CDATA[") {
            i += rest.find("]]>")? + 3;
            continue;
        }
        if rest.starts_with(close) {
            return Some(i);
        }
        i += rest.chars().next()?.len_utf8();
    }
    None
}

fn text(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("<![CDATA[") {
        out.push_str(&decode(&rest[..i]));
        let after = &rest[i + 9..];
        let j = after.find("]]>").unwrap_or(after.len());
        out.push_str(&after[..j]);
        rest = after.get(j + 3..).unwrap_or("");
    }
    out.push_str(&decode(rest));
    out.trim().to_string()
}

fn decode(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The simple children of an element: `(name, text)` for every `<name>text</name>` whose text
/// holds no further elements (nested elements are skipped, not descended into).
pub fn leaves(xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        let after = &rest[i + 1..];
        if after.starts_with(['/', '!', '?']) {
            // A closing tag, comment or CDATA outside a child: skip past it.
            let skip = if after.starts_with("![CDATA[") {
                after.find("]]>").map(|j| j + 3)
            } else {
                after.find('>').map(|j| j + 1)
            };
            match skip {
                Some(j) => {
                    rest = &after[j..];
                    continue;
                }
                None => break,
            }
        }
        let end = after
            .find(|c: char| c == '>' || c == '/' || c.is_whitespace())
            .unwrap_or(after.len());
        let name = &after[..end];
        if name.is_empty() {
            break;
        }
        let Some(gt) = after.find('>') else { break };
        if after[..gt].ends_with('/') {
            out.push((short(name, MAX_NAME), String::new()));
            rest = &after[gt + 1..];
            continue;
        }
        let Some(body) = first_block(&rest[i..], name) else {
            break;
        };
        // Advance past this element: `body` is a slice of `rest` (checked anyway: a hostile
        // NAS controls this text).
        let body_end = (body.as_ptr() as usize)
            .checked_sub(rest.as_ptr() as usize)
            .map(|o| o + body.len())
            .filter(|e| *e <= rest.len() && rest.is_char_boundary(*e))
            .unwrap_or(rest.len());
        let tail = &rest[body_end.max(i + 1)..];
        let close = format!("</{name}>");
        rest = tail.strip_prefix(close.as_str()).unwrap_or(tail);
        let plain = {
            let mut t = body.to_string();
            while let Some(a) = t.find("<![CDATA[") {
                let b = t[a..].find("]]>").map(|b| a + b + 3).unwrap_or(t.len());
                t.replace_range(a..b, "");
            }
            !t.contains('<')
        };
        if plain {
            out.push((short(name, MAX_NAME), short(&text(body), MAX_TEXT)));
        }
    }
    out
}

/// The first number in a text ("12.5 %", "1234 RPM", "45").
fn number(s: &str) -> Option<f64> {
    let start = s.find(|c: char| c.is_ascii_digit() || c == '-')?;
    let t: String = s[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    t.parse().ok()
}

fn pct_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// --------------------------------------------------------------------------- QNAP API

pub fn parse_sysinfo(xml: &str) -> NasSystem {
    let root = blocks(xml, "root").into_iter().next().unwrap_or(xml);
    let get = |n: &str| tag(root, n).unwrap_or_default();
    let num = |n: &str| tag(root, n).as_deref().and_then(number);
    let uptime = match (
        num("uptime_day"),
        num("uptime_hour"),
        num("uptime_min"),
        num("uptime_sec"),
    ) {
        (Some(d), Some(h), Some(m), s) => Some((d * 86_400.0 + h * 3600.0 + m * 60.0 + s.unwrap_or(0.0)) as u64),
        _ => None,
    };
    let fans = (1..=num("sysfan_count").unwrap_or(0.0).min(16.0) as u32)
        .filter_map(|i| {
            let rpm = tag(root, &format!("sysfan{i}")).as_deref().and_then(number)?;
            Some((format!("fan {i}"), rpm.max(0.0) as u32))
        })
        .collect();
    let model = blocks(xml, "model")
        .into_iter()
        .find_map(|m| tag(m, "displayModelName").or_else(|| tag(m, "modelName")))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| get("modelName"));
    let firmware = blocks(xml, "firmware")
        .into_iter()
        .find_map(|f| {
            let v = tag(f, "version")?;
            Some(match tag(f, "build") {
                Some(b) if !b.is_empty() => format!("{v} ({b})"),
                _ => v,
            })
        })
        .unwrap_or_default();
    NasSystem {
        model,
        hostname: get("server_name"),
        firmware,
        serial: get("serial_number"),
        uptime_secs: uptime,
        cpu_percent: num("cpu_usage"),
        mem_total_mb: num("total_memory"),
        mem_free_mb: num("free_memory"),
        cpu_temp_c: num("cpu_tempc"),
        sys_temp_c: num("sys_tempc"),
        fans,
    }
}

pub fn parse_disks(xml: &str) -> Vec<NasDisk> {
    let info = first_block(xml, "Disk_Info").unwrap_or(xml);
    blocks(info, "entry")
        .into_iter()
        .filter_map(|e| {
            let model = tag(e, "Model").unwrap_or_default();
            if model.is_empty() || model == "--" {
                return None;
            }
            let temp = first_block(e, "Temperature")
                .and_then(|t| tag(t, "oC").or_else(|| Some(text(t))))
                .as_deref()
                .and_then(number);
            const KNOWN: [&str; 8] = [
                "HDNo",
                "Model",
                "Serial",
                "Capacity",
                "Health",
                "Temperature",
                "Vendor",
                "ATADescription",
            ];
            let details = leaves(e)
                .into_iter()
                .filter(|(k, v)| !KNOWN.contains(&k.as_str()) && !v.is_empty() && v != "--")
                .take(40)
                .collect();
            Some(NasDisk {
                details,
                smart: Vec::new(),
                slot: tag(e, "HDNo").unwrap_or_default(),
                model,
                serial: tag(e, "Serial").unwrap_or_default(),
                capacity: tag(e, "Capacity").unwrap_or_default(),
                health: tag(e, "Health").unwrap_or_default(),
                temp_c: temp,
            })
        })
        .take(MAX_DISKS)
        .collect()
}

pub fn parse_volumes(xml: &str) -> Vec<NasVolume> {
    let uses: Vec<(String, Option<u64>, Option<u64>)> = blocks(xml, "volumeUse")
        .into_iter()
        .take(MAX_VOLUMES)
        .map(|u| {
            let n = |k: &str| tag(u, k).as_deref().and_then(number).map(|v| v as u64);
            (
                tag(u, "volumeValue").unwrap_or_default(),
                n("total_size"),
                n("free_size"),
            )
        })
        .collect();
    let list = blocks(xml, "volumeList").into_iter().next().unwrap_or("");
    blocks(list, "volume")
        .into_iter()
        .take(MAX_VOLUMES)
        .map(|v| {
            let id = tag(v, "volumeValue").unwrap_or_default();
            let usage = uses.iter().find(|u| u.0 == id);
            let label = tag(v, "volumeLabel")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Volume {id}"));
            NasVolume {
                name: label,
                status: tag(v, "volumeStat")
                    .or_else(|| tag(v, "volumeStatus"))
                    .unwrap_or_default(),
                total_bytes: usage.and_then(|u| u.1),
                free_bytes: usage.and_then(|u| u.2),
            }
        })
        .collect()
}

/// A logged-in session.
struct Session {
    base: String,
    sid: String,
    verify: bool,
}

async fn get(base: &str, path: &str, verify: bool) -> Result<String, String> {
    let url = format!("{}{path}", base.trim_end_matches('/'));
    let r = httpc::request("GET", &url, &[], b"", verify, TIMEOUT)
        .await
        .map_err(|e| e.message)?;
    httpc::check(&r, "NAS").map_err(|e| e.message)?;
    Ok(r.body)
}

async fn login(cfg: &NasConfig, username: &str, password: &str) -> Result<Session, String> {
    let pwd = crate::smtpc::b64(password.as_bytes());
    let path = format!(
        "/cgi-bin/authLogin.cgi?user={}&pwd={}&remme=1&service=1",
        pct_encode(username),
        pct_encode(&pwd)
    );
    let xml = get(&cfg.url, &path, cfg.verify_tls).await?;
    if tag(&xml, "authPassed").as_deref() != Some("1") {
        if tag(&xml, "need_2sv").as_deref() == Some("1") {
            return Err("this account uses 2-step verification; use an account without it".into());
        }
        return Err("login refused (user name or password)".into());
    }
    // As it is: it is sent back, never shown.
    let sid = first_block(&xml, "authSid")
        .map(text)
        .filter(|s| !s.is_empty())
        .ok_or("login: no session id")?;
    Ok(Session {
        base: cfg.url.clone(),
        sid,
        verify: cfg.verify_tls,
    })
}

impl Session {
    async fn call(&self, path: &str) -> Result<String, String> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let xml = get(
            &self.base,
            &format!("{path}{sep}sid={}", pct_encode(&self.sid)),
            self.verify,
        )
        .await?;
        if tag(&xml, "authPassed").as_deref() == Some("0") {
            return Err("session expired".into());
        }
        Ok(xml)
    }

    async fn read(&self) -> Result<(NasSystem, Vec<NasDisk>, Vec<NasVolume>, NasSection), String> {
        let sysxml = self
            .call("/cgi-bin/management/manaRequest.cgi?subfunc=sysinfo&hd=no&multicpu=1")
            .await?;
        let sys = parse_sysinfo(&sysxml);
        let net = parse_network(&sysxml);
        let disks = match self.call("/cgi-bin/disk/qsmart.cgi?func=all_hd_data").await {
            Ok(x) => parse_disks(&x),
            Err(e) => {
                warn!("nas: disks: {e}");
                Vec::new()
            }
        };
        let volumes = match self
            .call("/cgi-bin/management/chartReq.cgi?chart_func=disk_usage&disk_select=all&include=all")
            .await
        {
            Ok(x) => parse_volumes(&x),
            Err(e) => {
                warn!("nas: volumes: {e}");
                Vec::new()
            }
        };
        Ok((sys, disks, volumes, net))
    }

    /// Optional facts; a request the NAS does not answer just leaves its section out.
    async fn sections(&self) -> Vec<NasSection> {
        let mut out = Vec::new();
        for (title, path) in SECTIONS {
            match self.call(path).await {
                Ok(xml) => {
                    let s = if path.contains("firm_update") {
                        parse_firmware(title, &xml)
                    } else {
                        parse_section(title, &xml)
                    };
                    if !s.items.is_empty() {
                        out.push(s);
                    }
                }
                Err(e) => debug!("nas: {path}: {e}"),
            }
        }
        out
    }

    async fn logout(&self) {
        let _ = self.call("/cgi-bin/authLogout.cgi").await;
    }
}

/// One full read (login, read, logout) with the given settings.
pub async fn read_once(cfg: &NasConfig, username: &str, password: &str) -> Result<NasStatus, String> {
    let s = login(cfg, username, password).await?;
    let r = s.read().await;
    let sections = if r.is_ok() { s.sections().await } else { Vec::new() };
    s.logout().await;
    let (system, disks, volumes, net) = r?;
    let mut sections = sections;
    if !net.items.is_empty() {
        sections.insert(0, net);
    }
    Ok(NasStatus {
        link: NasLink::Connected,
        updated_at: Some(now()),
        system: Some(system),
        disks,
        volumes,
        password_set: true,
        username_set: true,
        sections,
    })
}

/// Read-only requests whose answers are shown as they come (QTS 4.3 answers the first one;
/// see `nas probe` for finding more).
const SECTIONS: [(&str, &str); 1] = [("韌體更新", "/cgi-bin/sys/sysRequest.cgi?subfunc=firm_update")];

/// The firmware-update answer, in plain words.
pub fn parse_firmware(title: &str, xml: &str) -> NasSection {
    let get = |n: &str| tag(xml, n).filter(|v| !v.is_empty() && v != "null");
    let mut items = Vec::new();
    match get("newVersion").as_deref() {
        Some("none") | Some("0") => items.push(("可用版本".into(), "已是最新版本".into())),
        Some(v) => items.push(("可用版本".into(), format!("{v}（可更新）"))),
        None => {}
    }
    if let Some(v) = get("updateCheckTime") {
        items.push(("上次檢查".into(), v));
    }
    if let Some(v) = get("updateFinishTime") {
        items.push(("上次更新".into(), v));
    }
    if let Some(v) = get("enableLiveUpdate") {
        items.push((
            "自動檢查更新".into(),
            if v == "1" { "開啟".into() } else { "關閉".into() },
        ));
    }
    if get("rebootSuggest").as_deref() == Some("1") {
        items.push(("建議".into(), "NAS 建議重新開機".into()));
    }
    NasSection {
        title: title.into(),
        items,
    }
}

/// Network interfaces, DNS and time zone from the sysinfo answer.
pub fn parse_network(xml: &str) -> NasSection {
    let root = blocks(xml, "root").into_iter().next().unwrap_or(xml);
    let get = |n: &str| tag(root, n).filter(|v| !v.is_empty());
    let n = get("nic_cnt").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0).min(8);
    let mut items = Vec::new();
    for i in 1..=n {
        let ip = get(&format!("eth_ip{i}")).unwrap_or_default();
        let up = get(&format!("eth_status{i}")).as_deref() == Some("1");
        let mut parts = vec![if up {
            "已連線".to_string()
        } else {
            "未連線".to_string()
        }];
        if up && ip != "0.0.0.0" && !ip.is_empty() {
            parts.insert(0, ip);
        }
        if let Some(sp) = get(&format!("eth_max_speed{i}")) {
            parts.push(format!("{sp} Mbps"));
        }
        if let Some(u) = get(&format!("eth_usage{i}")) {
            parts.push(u);
        }
        if let Some(m) = get(&format!("eth_mac{i}")) {
            parts.push(m);
        }
        items.push((format!("網路埠 {i}"), parts.join(" · ")));
    }
    let dns: Vec<String> = blocks(root, "DNS_LIST")
        .into_iter()
        .map(|d| short(&text(d), MAX_TEXT))
        .filter(|d| !d.is_empty())
        .take(8)
        .collect();
    if !dns.is_empty() {
        items.push(("DNS".into(), dns.join("、")));
    }
    if let Some(tz) = get("timezone") {
        items.push(("時區".into(), tz));
    }
    NasSection {
        title: "網路".into(),
        items,
    }
}

/// Names that are protocol noise rather than facts.
const NOISE: [&str; 6] = ["authPassed", "authSid", "errorValue", "result", "doQuick", "is_booting"];

pub fn parse_section(title: &str, xml: &str) -> NasSection {
    let root = blocks(xml, "func")
        .into_iter()
        .next()
        .and_then(|f| blocks(f, "ownContent").into_iter().next())
        .or_else(|| blocks(xml, "QDocRoot").into_iter().next())
        .unwrap_or(xml);
    let mut items: Vec<(String, String)> = leaves(root)
        .into_iter()
        .filter(|(k, v)| !v.is_empty() && !NOISE.contains(&k.as_str()))
        .take(30)
        .collect();
    // Some answers wrap everything in one more element.
    if items.is_empty() {
        for b in blocks(root, "root") {
            items.extend(
                leaves(b)
                    .into_iter()
                    .filter(|(k, v)| !v.is_empty() && !NOISE.contains(&k.as_str())),
            );
        }
        items.truncate(30);
    }
    NasSection {
        title: title.to_string(),
        items,
    }
}

/// Requests tried by `nas probe` (all reads: no settings change, no power action). Their
/// answers go to a file in the log folder so the parsers can be written against the real
/// NAS. Session ids are blanked.
const PROBES: [&str; 26] = [
    "/cgi-bin/management/manaRequest.cgi?subfunc=sysinfo&hd=no&multicpu=1",
    "/cgi-bin/management/manaRequest.cgi?subfunc=sysinfo&hd=yes&multicpu=1",
    "/cgi-bin/management/manaRequest.cgi?subfunc=sysinfo&sysHealth=1",
    "/cgi-bin/disk/qsmart.cgi?func=all_hd_data",
    "/cgi-bin/disk/qsmart.cgi?func=get_hd_smart_info&HDNo=1",
    "/cgi-bin/disk/qsmart.cgi?func=hd_smart_attr&HDNo=1",
    "/cgi-bin/disk/qsmart.cgi?func=smart_attr&HDNo=1",
    "/cgi-bin/disk/qsmart.cgi?func=get_test_result&HDNo=1",
    "/cgi-bin/disk/qsmart.cgi?func=get_schedule",
    "/cgi-bin/disk/qsmart.cgi?func=smart_schedule",
    "/cgi-bin/disk/disk_manage.cgi?func=extra_get&extra_vol_index=1",
    "/cgi-bin/management/chartReq.cgi?chart_func=disk_usage&disk_select=all&include=all",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=firm_update",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=ups",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=sys_setting",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=event_log",
    "/cgi-bin/disk/qsmart.cgi?func=get_smart_schedule",
    "/cgi-bin/disk/qsmart.cgi?func=smart_test_schedule",
    "/cgi-bin/disk/qsmart.cgi?func=get_hd_smart_attr&HDNo=1",
    "/cgi-bin/disk/qsmart.cgi?func=smart_info&HDNo=1",
    "/cgi-bin/disk/qsmart.cgi?func=all_hd_data&HDNo=1&smart=1",
    "/cgi-bin/disk/disk_manage.cgi?store=diskSmartInfo&func=extra_get&diskId=1",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=schedule",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=power_schedule",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=ntp",
    "/cgi-bin/sys/sysRequest.cgi?subfunc=hdd_standby",
];

/// Runs every probe request and writes the answers to `out`. Returns a one-line summary.
pub async fn probe(cfg: &NasConfig, username: &str, password: &str, out: &std::path::Path) -> Result<String, String> {
    let s = login(cfg, username, password).await?;
    let mut text = format!("NasLanManager NAS probe {}\nNAS {}\n\n", now(), cfg.url);
    let mut answered = 0;
    for path in PROBES {
        let r = s.call(path).await;
        let body = match &r {
            Ok(x) => {
                answered += 1;
                x.replace(&s.sid, "<sid>")
            }
            Err(e) => format!("(error: {e})"),
        };
        let shown: String = body.chars().take(60_000).collect();
        text.push_str(&format!("===== {path}\n{shown}\n\n"));
    }
    s.logout().await;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(out, text).map_err(|e| e.to_string())?;
    Ok(format!(
        "{answered}/{} requests answered; saved to {}",
        PROBES.len(),
        out.display()
    ))
}

// ------------------------------------------------------------------------------ runtime

#[derive(Clone, Default)]
pub struct NasHandle {
    status: Arc<Mutex<NasStatus>>,
    nudge: Arc<Notify>,
}

impl NasHandle {
    pub fn status(&self) -> NasStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn nudge(&self) {
        self.nudge.notify_one();
    }
}

fn update(app: &App, h: &NasHandle, f: impl FnOnce(&mut NasStatus)) {
    let changed = {
        let mut st = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.clone();
        f(&mut st);
        (*st != before).then(|| st.clone())
    };
    if let Some(st) = changed {
        let _ = app.event_sender().send(Event::Nas(Box::new(st)));
    }
}

/// What deserves a notification, compared with what was already reported.
#[derive(Default)]
pub struct Watch {
    /// Keys of conditions already reported (cleared when the condition ends).
    active: HashSet<String>,
}

impl Watch {
    /// (key, severity, title, body) for new conditions; ended ones are forgotten.
    pub fn check(&mut self, cfg: &NasConfig, s: &NasStatus) -> Vec<(String, Severity, String, String)> {
        let mut now_active = HashSet::new();
        let mut out = Vec::new();
        let mut raise = |key: String, sev, title: String, body: String, out: &mut Vec<_>| {
            if !self.active.contains(&key) {
                out.push((key.clone(), sev, title, body));
            }
            now_active.insert(key);
        };
        for d in &s.disks {
            if !d.healthy() {
                raise(
                    format!("disk-health:{}:{}", d.slot, d.serial),
                    Severity::Error,
                    format!("硬碟 {} 健康狀態：{}", d.slot, d.health),
                    format!("{} {}（序號 {}）", d.model, d.capacity, d.serial),
                    &mut out,
                );
            }
            // Hysteresis: stays "hot" until 3 °C below the limit.
            let key = format!("disk-temp:{}:{}", d.slot, d.serial);
            let limit = cfg.disk_temp_warn as f64 - if self.active.contains(&key) { 3.0 } else { 0.0 };
            if d.temp_c.is_some_and(|t| t >= limit) {
                raise(
                    key,
                    Severity::Warning,
                    format!("硬碟 {} 溫度 {:.0} °C", d.slot, d.temp_c.unwrap_or_default()),
                    format!("超過設定的 {} °C。{} {}", cfg.disk_temp_warn, d.model, d.capacity),
                    &mut out,
                );
            }
        }
        for v in &s.volumes {
            if let Some(p) = v.used_percent().filter(|p| *p >= cfg.volume_warn_percent as f64) {
                raise(
                    format!("volume-full:{}", v.name),
                    Severity::Warning,
                    format!("儲存區 {} 已使用 {p:.0}%", v.name),
                    format!(
                        "剩餘 {}，共 {}。",
                        v.free_bytes.map(nlm_core::nas::human_bytes).unwrap_or_default(),
                        v.total_bytes.map(nlm_core::nas::human_bytes).unwrap_or_default()
                    ),
                    &mut out,
                );
            }
        }
        self.active = now_active;
        out
    }
}

async fn notify(app: &App, origin: &str, key: &str, severity: Severity, title: String, body: String) {
    let n = NewNotification {
        source: Source::Nas,
        origin: origin.to_string(),
        severity,
        title,
        body,
        tags: vec!["nas".into()],
        raw: None,
        dedupe_key: Some(format!("nas:{key}")),
        received_at: now(),
    };
    if let Err(e) = app.ingest(n.clamp()).await {
        warn!("nas: storing a notification failed: {e}");
    }
}

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> NasHandle {
    let h = NasHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut watch_ = Watch::default();
        let mut failures = 0u32;
        let mut lost = false;
        let mut last_key: Option<(NasConfig, String, String)> = None;
        loop {
            let (cfg, username, password) = app.nas_access().await;
            let password_set = !password.is_empty();
            let username_set = !username.is_empty();
            let wait = Duration::from_secs(cfg.poll_minutes.clamp(1, 1440) as u64 * 60);
            if !cfg.enabled || cfg.issue().is_some() || !password_set || !username_set {
                update(&app, &h, |s| {
                    *s = NasStatus {
                        link: if cfg.enabled && !username_set {
                            NasLink::Failed("no user name stored".into())
                        } else if cfg.enabled && !password_set {
                            NasLink::Failed("no password stored".into())
                        } else {
                            NasLink::Off
                        },
                        password_set,
                        username_set,
                        ..Default::default()
                    }
                });
                last_key = None;
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                    _ = h.nudge.notified() => {}
                    _ = stop.changed() => break,
                }
                continue;
            }
            let key = (cfg.clone(), username.clone(), password.clone());
            if last_key.as_ref() != Some(&key) {
                watch_ = Watch::default();
                failures = 0;
                lost = false;
                update(&app, &h, |s| s.link = NasLink::Connecting);
                last_key = Some(key);
            }
            let origin = cfg.url.clone();
            match read_once(&cfg, &username, &password).await {
                Ok(st) => {
                    if lost {
                        notify(
                            &app,
                            &origin,
                            "link-back",
                            Severity::Info,
                            "NAS 已恢復連線".into(),
                            String::new(),
                        )
                        .await;
                        lost = false;
                    }
                    failures = 0;
                    for (key, sev, title, body) in watch_.check(&cfg, &st) {
                        info!("nas: {title}");
                        notify(&app, &origin, &key, sev, title, body).await;
                    }
                    update(&app, &h, |s| *s = st);
                }
                Err(e) => {
                    failures += 1;
                    if failures == LOST_AFTER {
                        warn!("nas: {origin}: {e}");
                        notify(
                            &app,
                            &origin,
                            "link",
                            Severity::Warning,
                            "無法讀取 NAS 狀態".into(),
                            e.clone(),
                        )
                        .await;
                        lost = true;
                    }
                    update(&app, &h, |s| {
                        s.link = NasLink::Failed(e.clone());
                        s.password_set = password_set;
                        s.username_set = username_set;
                    });
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(if failures > 0 { wait.min(Duration::from_secs(120)) } else { wait }) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
    });
    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hostile NAS answer of many same-named siblings is read in linear time (each child
    /// once), not by rescanning the rest of the document for every child.
    #[test]
    fn many_siblings_are_read_in_linear_time() {
        let body = "<a>1</a>".repeat(32 * 1024);
        let started = std::time::Instant::now();
        let v = leaves(&body);
        assert_eq!(v.len(), 32 * 1024);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// A hostile NAS cannot create an unbounded number of disks (and notifications).
    #[test]
    fn disk_count_is_capped() {
        let one = |i: usize| format!("<entry><HDNo>{i}</HDNo><Model>M</Model><Serial>S{i}</Serial></entry>");
        let xml = format!("<Disk_Info>{}</Disk_Info>", (0..500).map(one).collect::<String>());
        assert_eq!(parse_disks(&xml).len(), MAX_DISKS);
    }

    /// A hostile NAS cannot make its state larger than a frame: elements nested in each other
    /// give the same text several times, and control characters grow in JSON.
    #[test]
    fn texts_are_limited() {
        let started = std::time::Instant::now();
        let nested = |names: &[String], inner: &str| {
            let open: String = names.iter().map(|n| format!("<{n}>")).collect();
            let close: String = names.iter().rev().map(|n| format!("</{n}>")).collect();
            format!("{open}{inner}{close}")
        };
        for junk in ["\u{1}", "\"", "\u{1F4BE}"] {
            let junk = junk.repeat(240 * 1024 / junk.len());
            let ports: Vec<String> = (1..=8)
                .flat_map(|i| ["eth_ip", "eth_max_speed", "eth_usage", "eth_mac"].map(|n| format!("{n}{i}")))
                .chain(["DNS_LIST", "timezone", "server_name", "serial_number"].map(String::from))
                .collect();
            let xml = format!("<root><nic_cnt>8</nic_cnt>{}</root>", nested(&ports, &junk));
            let fields = ["HDNo", "Model", "Serial", "Capacity", "Health"].map(String::from);
            let disk = format!(
                "<Disk_Info><entry>{}<other>{junk}</other></entry></Disk_Info>",
                nested(&fields, &junk)
            );
            let volumes = "<volume><volumeValue>1</volumeValue></volume>".repeat(5000);
            let st = NasStatus {
                system: Some(parse_sysinfo(&xml)),
                disks: parse_disks(&disk),
                volumes: parse_volumes(&format!("<volumeList>{volumes}</volumeList>")),
                sections: vec![parse_network(&xml), parse_section("s", &format!("<a>{junk}</a>"))],
                ..Default::default()
            };
            assert_eq!(st.disks.len(), 1);
            assert!(st.volumes.len() <= 128);
            assert!(st.disks[0].model.chars().count() <= 256);
            assert!(!st.disks[0].details.is_empty());
            let size = serde_json::to_vec(&st).unwrap().len();
            assert!(size < 256 * 1024, "{size}");
        }
        assert!(started.elapsed() < Duration::from_secs(60));
    }

    /// A replaced control character never makes another word of a value that is judged.
    #[test]
    fn a_cleaned_health_is_not_a_good_one() {
        let xml = "<Disk_Info><entry><Model>M</Model><Health>Go\u{1}od</Health></entry></Disk_Info>";
        assert!(!parse_disks(xml)[0].healthy());
    }

    /// Inputs that once crashed the NAS reader (found by fuzzing).
    #[test]
    fn adversarial_xml_does_not_panic() {
        let crash = b"<</<+>]\xffIn</<>fjU><<\x0bkDs_In</<>foQ><<\n\x00\x00\x00\x00.\x00\xca\x00\xbd\x90\x9cQ/>";
        for x in [
            String::from_utf8_lossy(crash).into_owned(),
            "<a/><b>1</b>".into(),
            "<a><a/></a>".into(),
            "<x>é</x><y/>".into(),
        ] {
            let _ = leaves(&x);
            let _ = parse_section("s", &x);
        }
        assert_eq!(
            leaves("<a/><b>1</b>"),
            vec![("a".into(), String::new()), ("b".into(), "1".into())]
        );
    }
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub const SYSINFO: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<QDocRoot version="1.0"><authPassed><![CDATA[1]]></authPassed>
<model><modelName><![CDATA[TS-X53B]]></modelName><displayModelName><![CDATA[TS-453B]]></displayModelName></model>
<firmware><version><![CDATA[4.3.3]]></version><build><![CDATA[20180126]]></build></firmware>
<func><ownContent><root>
<server_name><![CDATA[NAS-Home]]></server_name><serial_number><![CDATA[Q123]]></serial_number>
<cpu_usage><![CDATA[12.5 %]]></cpu_usage><total_memory><![CDATA[7862.2]]></total_memory><free_memory><![CDATA[5021.0]]></free_memory>
<cpu_tempc>45</cpu_tempc><sys_tempc>38</sys_tempc>
<uptime_day>3</uptime_day><uptime_hour>4</uptime_hour><uptime_min>5</uptime_min><uptime_sec>6</uptime_sec>
<sysfan_count>1</sysfan_count><sysfan1><![CDATA[987 RPM]]></sysfan1>
</root></ownContent></func></QDocRoot>"#;

    pub const DISKS: &str = r#"<QDocRoot><authPassed><![CDATA[1]]></authPassed><Disk_Info>
<entry><HDNo><![CDATA[1]]></HDNo><Model><![CDATA[WDC WD40EFRX]]></Model><Capacity><![CDATA[3.64 TB]]></Capacity><Health><![CDATA[Good]]></Health><Temperature><oC>36</oC><oF>96</oF></Temperature><Serial><![CDATA[WD-1]]></Serial></entry>
<entry><HDNo><![CDATA[2]]></HDNo><Model><![CDATA[ST4000VN008]]></Model><Capacity><![CDATA[3.64 TB]]></Capacity><Health><![CDATA[Warning]]></Health><Temperature><oC>58</oC></Temperature><Serial><![CDATA[ZD-2]]></Serial></entry>
<entry><HDNo><![CDATA[3]]></HDNo><Model><![CDATA[--]]></Model></entry>
</Disk_Info></QDocRoot>"#;

    pub const VOLUMES: &str = r#"<QDocRoot><authPassed><![CDATA[1]]></authPassed>
<volumeList><volume><volumeValue><![CDATA[1]]></volumeValue><volumeLabel><![CDATA[DataVol1]]></volumeLabel><volumeStat><![CDATA[Ready]]></volumeStat></volume></volumeList>
<volumeUseList><volumeUse><volumeValue><![CDATA[1]]></volumeValue><total_size><![CDATA[1000000000]]></total_size><free_size><![CDATA[50000000]]></free_size></volumeUse></volumeUseList>
</QDocRoot>"#;

    #[test]
    fn xml_helpers() {
        assert_eq!(tag("<a><b><![CDATA[x</b>y]]></b></a>", "b").as_deref(), Some("x</b>y"));
        assert_eq!(tag("<ab>1</ab><a>2</a>", "a").as_deref(), Some("2"));
        assert_eq!(blocks("<e>1</e><e/><e x=\"1\">3</e>", "e"), ["1", "", "3"]);
        assert_eq!(tag("<t>&lt;ok&amp;</t>", "t").as_deref(), Some("<ok&"));
        assert_eq!(number("12.5 %"), Some(12.5));
        assert_eq!(pct_encode("a b+/="), "a%20b%2B%2F%3D");
    }

    #[test]
    fn qnap_parsing_and_watch() {
        let s = parse_sysinfo(SYSINFO);
        assert_eq!(
            (s.model.as_str(), s.hostname.as_str(), s.firmware.as_str()),
            ("TS-453B", "NAS-Home", "4.3.3 (20180126)")
        );
        assert_eq!(
            (s.cpu_percent, s.cpu_temp_c, s.uptime_secs),
            (Some(12.5), Some(45.0), Some(3 * 86_400 + 4 * 3600 + 5 * 60 + 6))
        );
        assert_eq!(s.fans, vec![("fan 1".to_string(), 987)]);
        let d = parse_disks(DISKS);
        assert_eq!(d.len(), 2, "empty slot skipped");
        assert_eq!(
            (d[1].slot.as_str(), d[1].health.as_str(), d[1].temp_c),
            ("2", "Warning", Some(58.0))
        );
        let v = parse_volumes(VOLUMES);
        assert_eq!((v[0].name.as_str(), v[0].status.as_str()), ("DataVol1", "Ready"));
        assert_eq!(v[0].used_percent(), Some(95.0));
        let st = NasStatus {
            disks: d,
            volumes: v,
            ..Default::default()
        };
        let cfg = NasConfig::default();
        let mut w = Watch::default();
        let first = w.check(&cfg, &st);
        let titles: Vec<&str> = first.iter().map(|x| x.2.as_str()).collect();
        assert_eq!(
            titles,
            [
                "硬碟 2 健康狀態：Warning",
                "硬碟 2 溫度 58 °C",
                "儲存區 DataVol1 已使用 95%"
            ]
        );
        assert!(w.check(&cfg, &st).is_empty(), "reported once");
        // Cooling to 53 °C (limit 55, hysteresis 3) keeps it hot; 51 °C ends it.
        let mut cooler = st.clone();
        cooler.disks[1].temp_c = Some(53.0);
        assert!(w.check(&cfg, &cooler).is_empty());
        cooler.disks[1].temp_c = Some(51.0);
        assert!(w.check(&cfg, &cooler).is_empty());
        cooler.disks[1].temp_c = Some(56.0);
        assert_eq!(w.check(&cfg, &cooler).len(), 1, "hot again");
    }

    /// A fake QTS: login, the three calls, logout.
    #[tokio::test]
    async fn reads_a_fake_qts() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split(' ').nth(1).unwrap_or("").to_string();
                let body = if path.starts_with("/cgi-bin/authLogin.cgi") {
                    // "secret" in base64 is "c2VjcmV0".
                    if path.contains("pwd=c2VjcmV0") {
                        "<QDocRoot><authPassed><![CDATA[1]]></authPassed><authSid><![CDATA[abc123]]></authSid></QDocRoot>"
                    } else {
                        "<QDocRoot><authPassed><![CDATA[0]]></authPassed></QDocRoot>"
                    }
                } else if !path.contains("sid=abc123") {
                    "<QDocRoot><authPassed><![CDATA[0]]></authPassed></QDocRoot>"
                } else if path.contains("subfunc=sysinfo") {
                    SYSINFO
                } else if path.contains("qsmart") {
                    DISKS
                } else if path.contains("chartReq") {
                    VOLUMES
                } else {
                    "<QDocRoot/>"
                };
                let _ = s
                    .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes())
                    .await;
            }
        });
        let cfg = NasConfig {
            enabled: true,
            url: format!("http://{addr}"),
            ..Default::default()
        };
        let st = read_once(&cfg, "admin", "secret").await.unwrap();
        assert_eq!(st.system.unwrap().model, "TS-453B");
        assert_eq!((st.disks.len(), st.volumes.len()), (2, 1));
        assert!(read_once(&cfg, "admin", "wrong")
            .await
            .unwrap_err()
            .contains("login refused"));
    }

    #[test]
    fn leaves_and_sections() {
        let x =
            "<entry><HDNo><![CDATA[1]]></HDNo><Temperature><oC>35</oC></Temperature><Empty/><Type>HDD</Type></entry>";
        let e = blocks(x, "entry")[0];
        assert_eq!(
            leaves(e),
            vec![
                ("HDNo".to_string(), "1".to_string()),
                ("Empty".to_string(), String::new()),
                ("Type".to_string(), "HDD".to_string())
            ]
        );
        let fw = "<QDocRoot><authPassed><![CDATA[1]]></authPassed><func><name>firm_update</name><ownContent>\
            <newVersion><![CDATA[4.3.3.2420]]></newVersion><build>20230512</build><x/></ownContent></func></QDocRoot>";
        let s = parse_section("韌體更新", fw);
        let f = parse_firmware("韌體更新", fw);
        assert_eq!(f.items[0].1, "4.3.3.2420（可更新）");
        let sysxml = "<root><nic_cnt>2</nic_cnt><eth_status1>1</eth_status1><eth_ip1>192.168.137.92</eth_ip1>\
            <eth_max_speed1>1000</eth_max_speed1><eth_status2>0</eth_status2><eth_ip2>0.0.0.0</eth_ip2>\
            <dnsInfo><DNS_LIST> 8.8.4.4</DNS_LIST><DNS_LIST> 8.8.8.8</DNS_LIST></dnsInfo><timezone>(GMT+08:00) Taipei</timezone></root>";
        let n = parse_network(sysxml);
        assert_eq!(n.items[0].1, "192.168.137.92 · 已連線 · 1000 Mbps");
        assert_eq!(n.items[1].1, "未連線");
        assert_eq!(n.items[2].1, "8.8.4.4、8.8.8.8");
        assert_eq!(
            s.items,
            vec![
                ("newVersion".into(), "4.3.3.2420".into()),
                ("build".into(), "20230512".into())
            ]
        );
        let d = parse_disks(DISKS);
        assert!(d.iter().all(|d| d.details.iter().all(|(k, _)| k != "Model")));
    }
}
