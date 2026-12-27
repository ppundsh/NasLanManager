//! Direct-link page (Windows 11 settings style): the DHCP state with its leases, then one
//! card each for the mode, the adapter, the DHCP settings and the fixed addresses. "Edit"
//! opens a dialog working on a copy of the saved configuration; "save" applies it through
//! UAC ([`ConfigChange::Network`]) after [`NetworkConfig::issues`] and the adapter checks.

use crate::bridge::{Asked, ConfigChange, NetView, Origin, UiCommand, UiEvent};
use crate::form::{
    begin_card, begin_dialog, bw, card_header, end_card, end_dialog, field_row, header_mid, row_label, seam,
    value_rows, El, Form, FormPage, Tone,
};
use crate::text::{tr, Lang};
use nlm_core::config::{AppConfig, NetworkConfig, NetworkMode, Reservation};
use nlm_core::net::{
    dhcp_blockers, Adapter, AdapterKind, DhcpState, DhcpStatus, DhcpWait, DhcpWarning, Ineligible, Ipv4Cidr, Neighbor,
};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput as ti;
use nlm_fluent::Rect;
use std::net::Ipv4Addr;

const MODES: [NetworkMode; 4] = [
    NetworkMode::Off,
    NetworkMode::ManagedOnly,
    NetworkMode::ManagedWithNat,
    NetworkMode::Ics,
];

fn mode_label(l: Lang, m: NetworkMode) -> &'static str {
    match m {
        NetworkMode::Off => tr(l, "關閉", "Off"),
        NetworkMode::ManagedOnly => tr(l, "僅管理", "Managed"),
        NetworkMode::ManagedWithNat => tr(l, "管理＋上網", "Managed + internet"),
        NetworkMode::Ics => tr(l, "ICS（相容）", "ICS (compat.)"),
    }
}

fn mode_help(l: Lang, m: NetworkMode) -> &'static str {
    match m {
        NetworkMode::Off => tr(
            l,
            "不管理直連網路；先前的變更會全部撤銷",
            "The direct link is not managed; earlier changes are undone",
        ),
        NetworkMode::ManagedOnly => tr(
            l,
            "本軟體配發位址（可固定 NAS 的 IP），NAS 不能經這台電腦上網",
            "This software hands out addresses (fixed NAS IP); no internet for the NAS",
        ),
        NetworkMode::ManagedWithNat => tr(
            l,
            "同上，另以 WinNAT 讓 NAS 經這台電腦上網",
            "As above, plus WinNAT so the NAS can reach the internet",
        ),
        NetworkMode::Ics => tr(
            l,
            "交給 Windows 網際網路連線共用；本軟體只撤銷自己的變更",
            "Left to Windows Internet Connection Sharing; only our changes are undone",
        ),
    }
}

/// Editable DHCP settings, in tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Host,
    Lease,
    RangeStart,
    RangeEnd,
    Dns,
}

const FIELDS: [Field; 5] = [
    Field::Host,
    Field::Lease,
    Field::RangeStart,
    Field::RangeEnd,
    Field::Dns,
];

impl Field {
    fn label(self, l: Lang) -> &'static str {
        match self {
            Field::Host => tr(l, "本機 IP／前綴", "Host IP / prefix"),
            Field::Lease => tr(l, "租約（分鐘）", "Lease (minutes)"),
            Field::RangeStart => tr(l, "派發範圍：起", "Range start"),
            Field::RangeEnd => tr(l, "派發範圍：迄", "Range end"),
            Field::Dns => tr(l, "DNS（管理＋上網時發給 NAS）", "DNS (managed + internet)"),
        }
    }

    fn placeholder(self, l: Lang) -> &'static str {
        match self {
            Field::Host => "192.168.137.1/24",
            Field::Lease => "1440",
            Field::RangeStart => "192.168.137.100",
            Field::RangeEnd => "192.168.137.199",
            Field::Dns => tr(l, "空白＝沿用對外網卡的 DNS", "empty = the uplink's DNS"),
        }
    }

    /// The field's text for a configuration.
    fn show(self, n: &NetworkConfig) -> String {
        match self {
            Field::Host => format!("{}/{}", n.host_address, n.prefix_len),
            Field::Lease => (n.dhcp.lease_secs / 60).to_string(),
            Field::RangeStart => n.dhcp.range_start.to_string(),
            Field::RangeEnd => n.dhcp.range_end.to_string(),
            Field::Dns => n.nat_dns.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", "),
        }
    }
}

/// A parsed field value.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Host(Ipv4Addr, u8),
    Minutes(u32),
    Addr(Ipv4Addr),
    List(Vec<Ipv4Addr>),
}

fn parse_field(f: Field, text: &str, l: Lang) -> Result<Value, &'static str> {
    let text = text.trim();
    let bad_ip = tr(l, "不是有效的 IPv4 位址", "not a valid IPv4 address");
    match f {
        Field::Host => {
            let (ip, prefix) = match text.split_once('/') {
                Some((a, p)) => (
                    a,
                    p.parse::<u8>()
                        .map_err(|_| tr(l, "前綴需為 8–30", "prefix must be 8–30"))?,
                ),
                None => (text, 24),
            };
            let ip: Ipv4Addr = ip.parse().map_err(|_| bad_ip)?;
            if !(8..=30).contains(&prefix) {
                return Err(tr(l, "前綴需為 8–30", "prefix must be 8–30"));
            }
            Ok(Value::Host(ip, prefix))
        }
        Field::Lease => {
            let (lo, hi) = NetworkConfig::LEASE_SECS;
            match text.parse::<u32>() {
                Ok(v) if (lo / 60..=hi / 60).contains(&v) => Ok(Value::Minutes(v)),
                _ => Err(tr(l, "需為 2–43200 分鐘", "2–43200 minutes")),
            }
        }
        Field::RangeStart | Field::RangeEnd => text.parse().map(Value::Addr).map_err(|_| bad_ip),
        Field::Dns => text
            .split([',', ' '])
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<Ipv4Addr>().map_err(|_| bad_ip))
            .collect::<Result<Vec<_>, _>>()
            .and_then(|v| {
                if v.len() > 3 {
                    Err(tr(l, "最多 3 個", "at most 3"))
                } else {
                    Ok(Value::List(v))
                }
            }),
    }
}

/// Wired physical adapters (the ones worth offering).
fn candidates(view: &NetView) -> Vec<&Adapter> {
    view.report
        .adapters
        .as_ref()
        .map(|l| {
            l.iter()
                .filter(|a| a.kind == AdapterKind::Ethernet && !a.virtual_adapter)
                .collect()
        })
        .unwrap_or_default()
}

/// Host address for an adapter: its current usable address, ICS's 192.168.137.1/24 when ICS
/// serves it, else what the draft has.
pub fn host_for(a: &Adapter, current: Ipv4Cidr) -> Ipv4Cidr {
    if let Some(c) = a
        .ipv4
        .iter()
        .find(|c| !c.addr.is_link_local() && (8..=30).contains(&c.prefix))
    {
        return *c;
    }
    if a.ics == Some(nlm_core::net::IcsRole::Private) {
        return Ipv4Cidr {
            addr: Ipv4Addr::new(192, 168, 137, 1),
            prefix: 24,
        };
    }
    current
}

/// The dialogs of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetDlg {
    Mode,
    Adapter,
    Dhcp,
    Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetHit {
    Refresh,
    Edit(NetDlg),
    Save,
    Cancel,
    Mode(NetworkMode),
    Adapter(u32),
    Whitelist,
    RemoveReservation(usize),
    AddNeighbor(usize),
}

fn dhcp_line(l: Lang, st: &DhcpStatus) -> (String, Tone) {
    match &st.state {
        DhcpState::Disabled => (
            tr(l, "DHCP 未啟用（模式為關閉或 ICS）", "DHCP off (mode off or ICS)").into(),
            Tone::Secondary,
        ),
        DhcpState::Running => (tr(l, "DHCP 運作中", "DHCP running").into(), Tone::Ok),
        DhcpState::Failed(e) => (format!("{}{e}", tr(l, "DHCP 錯誤：", "DHCP error: ")), Tone::Err),
        DhcpState::Waiting(w) => {
            let why = match w {
                DhcpWait::NotConfigured => tr(l, "尚未選擇網卡", "no adapter selected").to_string(),
                DhcpWait::AdapterNotFound => tr(l, "找不到選定的網卡", "selected adapter not found").to_string(),
                DhcpWait::AddressMismatch { expected, .. } => match l {
                    Lang::Zh => format!("網卡還不是 {expected}（請儲存設定）"),
                    Lang::En => format!("adapter is not {expected} yet (save)"),
                    Lang::Ja => format!("アダプターがまだ {expected} ではありません（設定を保存してください）"),
                },
                DhcpWait::Blocked(b) => b
                    .iter()
                    .map(|x| x.describe(l == Lang::Zh))
                    .collect::<Vec<_>>()
                    .join(if l.cjk() { "、" } else { "; " }),
                DhcpWait::ProbeFailed(e) => e.clone(),
            };
            (
                format!("{}{why}", tr(l, "DHCP 等待中：", "DHCP waiting: ")),
                Tone::Caution,
            )
        }
    }
}

fn adapter_verdict(l: Lang, a: &Adapter, view: &NetView) -> (String, Tone, bool) {
    let owners = view.report.udp67.as_deref().unwrap_or(&[]);
    let b = dhcp_blockers(a, view.report.ics_error.is_none(), owners, 0);
    // Our own DHCP socket and ICS are expected on the selected adapter; mode switching
    // handles them.
    let hard: Vec<Ineligible> = b.iter().copied().filter(|x| !x.is_transient()).collect();
    if hard.is_empty() {
        let note = if b.contains(&Ineligible::IcsPrivate) {
            tr(l, "可使用（目前由 ICS 管理）", "usable (ICS manages it now)")
        } else {
            tr(l, "可使用", "usable")
        };
        (note.into(), Tone::Ok, true)
    } else {
        let r: Vec<&str> = hard.iter().map(|x| x.describe(l == Lang::Zh)).collect();
        (r.join(if l.cjk() { "、" } else { "; " }), Tone::Muted, false)
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Direct-link page (Windows 11 settings style): the state, then one card per setting
/// (mode, adapter, DHCP, fixed addresses) showing what is saved, each edited in a dialog
/// whose "save" applies the network configuration through UAC.
pub struct NetworkPage {
    lang: Lang,
    view: Option<NetView>,
    /// The configuration being edited in the open dialog (a copy of the saved one).
    draft: Option<AppConfig>,
    editing: Option<NetDlg>,
    form: Form<Field>,
    busy: bool,
    result: Option<Result<Vec<String>, String>>,
    error: Option<String>,
    pub connected: bool,
    pub commands: Vec<UiCommand>,
}

impl NetworkPage {
    pub fn new(lang: Lang) -> Self {
        Self {
            lang,
            view: None,
            draft: None,
            editing: None,
            form: Form::default(),
            busy: false,
            result: None,
            error: None,
            connected: false,
            commands: Vec::new(),
        }
    }

    pub fn load(&mut self) {
        self.commands.push(UiCommand::LoadNetwork);
    }

    fn saved(&self) -> Option<&AppConfig> {
        self.view.as_ref().map(|v| &v.config)
    }

    /// Fills the DHCP boxes from the draft.
    fn fill(&mut self) {
        let Some(d) = self.draft.clone() else { return };
        for f in FIELDS {
            let accept = match f {
                Field::Host => ti::cidr_char,
                Field::Lease => ti::digit_char,
                Field::RangeStart | Field::RangeEnd => ti::ipv4_char,
                Field::Dns => ti::ipv4_list_char,
            };
            let max = match f {
                Field::Host => 18,
                Field::Lease => 5,
                Field::Dns => 63,
                _ => 15,
            };
            self.form.set(f, &f.show(&d.network), max, accept, false);
        }
        self.form.set_default(Field::Lease, "1440");
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Network(v) => {
                self.view = Some(*v);
                self.error = None;
            }
            UiEvent::NetworkApplied(o, r) if o == Origin::Network && self.busy => {
                self.busy = false;
                if r.is_ok() {
                    self.editing = None;
                }
                self.result = Some(r);
                self.load();
            }
            UiEvent::Dhcp(st) => {
                if let Some(v) = &mut self.view {
                    v.dhcp = st;
                }
            }
            // Only the first read waits for this (a save has its own answer on every path),
            // and only an error of that read is this page's.
            UiEvent::Error(Asked::Network, e) if self.view.is_none() => self.error = Some(e),
            _ => {}
        }
    }

    fn selected<'a>(&self, view: &'a NetView, cfg: &AppConfig) -> Option<&'a Adapter> {
        let id = cfg.network.interface_id.as_deref()?;
        candidates(view).into_iter().find(|a| a.guid.eq_ignore_ascii_case(id))
    }

    fn select_adapter(&mut self, if_index: u32) {
        let Some(view) = &self.view else { return };
        let Some(a) = candidates(view).into_iter().find(|a| a.if_index == if_index).cloned() else {
            return;
        };
        let Some(d) = &mut self.draft else { return };
        let current = Ipv4Cidr {
            addr: d.network.host_address,
            prefix: d.network.prefix_len,
        };
        let host = host_for(&a, current);
        d.network.interface_id = Some(a.guid.clone());
        d.network.move_subnet(host.addr, host.prefix);
    }

    /// Devices seen on the draft's adapter that have no fixed address yet.
    fn new_neighbors(&self) -> Vec<Neighbor> {
        let (Some(view), Some(d)) = (&self.view, &self.draft) else {
            return Vec::new();
        };
        let Some(a) = self.selected(view, d) else {
            return Vec::new();
        };
        let own: Vec<String> = a
            .mac
            .iter()
            .filter_map(|m| nlm_core::config::normalize_mac(m))
            .collect();
        view.report
            .neighbors
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|n| n.if_index == a.if_index)
            .filter(|n| {
                nlm_core::config::normalize_mac(&n.mac).is_some_and(|m| {
                    !own.contains(&m)
                        && !d
                            .network
                            .dhcp
                            .reservations
                            .iter()
                            .any(|r| nlm_core::config::normalize_mac(&r.mac).as_deref() == Some(m.as_str()))
                })
            })
            .cloned()
            .collect()
    }

    fn add_neighbor(&mut self, n: &Neighbor) {
        let Some(d) = &mut self.draft else { return };
        let Some(mac) = nlm_core::config::normalize_mac(&n.mac) else {
            return;
        };
        let h = Ipv4Cidr {
            addr: d.network.host_address,
            prefix: d.network.prefix_len,
        };
        // Its current address when it fits the subnet; else the first free one from .10.
        let ip = if h.contains(n.ip) && n.ip != h.addr && n.ip != h.network() {
            n.ip
        } else {
            let net = u32::from(h.network());
            (10..100)
                .map(|i| Ipv4Addr::from(net + i))
                .find(|ip| *ip != h.addr && !d.network.dhcp.reservations.iter().any(|r| r.ip == *ip))
                .unwrap_or(n.ip)
        };
        d.network.dhcp.reservations.push(Reservation {
            mac,
            ip,
            label: "NAS".into(),
        });
    }

    /// The draft with the DHCP boxes written in, or why it cannot be saved.
    fn compose(&self) -> Result<AppConfig, String> {
        let l = self.lang;
        let mut d = self
            .draft
            .clone()
            .ok_or_else(|| tr(l, "尚未載入", "Not loaded yet").to_string())?;
        if self.editing == Some(NetDlg::Dhcp) {
            for f in FIELDS {
                let v = parse_field(f, &self.form.text(f), l).map_err(|e| format!("{}：{e}", f.label(l)))?;
                let n = &mut d.network;
                match v {
                    Value::Host(ip, p) => n.move_subnet(ip, p),
                    Value::Minutes(m) => n.dhcp.lease_secs = m * 60,
                    Value::Addr(ip) if f == Field::RangeStart => n.dhcp.range_start = ip,
                    Value::Addr(ip) => n.dhcp.range_end = ip,
                    Value::List(list) => n.nat_dns = list,
                }
            }
        }
        let managed = matches!(d.network.mode, NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat);
        if managed {
            let view = self.view.as_ref().ok_or("")?;
            let Some(a) = self.selected(view, &d) else {
                return Err(tr(l, "請先選擇網卡", "Select an adapter first").into());
            };
            if !a.gateways.is_empty() {
                return Err(tr(l, "這張網卡是對外網路，不能使用", "This adapter is an uplink").into());
            }
            if let Some(i) = d.network.issues().first() {
                return Err(i.describe(l == Lang::Zh));
            }
        }
        Ok(d)
    }

    fn build_page(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<NetHit, Field>>, i32) {
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let gap = s(m::CARD_GAP).max(s(12));
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let Some(view) = &self.view else {
            v.push(El::Text(
                Rect::new(x, y, cw, s(20)),
                self.error
                    .clone()
                    .unwrap_or_else(|| tr(l, "載入中…", "Loading…").into()),
                Font::Caption,
                if self.error.is_some() { Tone::Err } else { Tone::Muted },
            ));
            return (v, y + s(40));
        };
        let cfg = &view.config;
        let on = self.connected && !self.busy && self.editing.is_none();
        let edit = tr(l, "編輯", "Edit");

        // ---- state: DHCP, adapter, leases, warnings
        let ci = begin_card(&mut v, x, y, cw);
        let st = &view.dhcp;
        let sub = match (&st.adapter, st.host) {
            (Some(a), Some(h)) => match l {
                Lang::Zh => format!("{a} · {h} · 收 {} 送 {}", st.received, st.sent),
                Lang::En => format!("{a} · {h} · in {} out {}", st.received, st.sent),
                Lang::Ja => format!("{a} · {h} · 受信 {} 送信 {}", st.received, st.sent),
            },
            (Some(a), None) => a.clone(),
            _ => String::new(),
        };
        let (line, tone) = dhcp_line(l, st);
        let hy = card_header(&mut v, x, y, cw, &line, Some((sub, Tone::Secondary)), dpi);
        v.push(El::Icon(
            Rect::new(x + cw - pad - s(32) + s(6), header_mid(y, hy) - s(16), s(32), s(32)),
            NetHit::Refresh,
            crate::form::REFRESH,
            tr(l, "重新整理", "Refresh").into(),
            self.connected,
        ));
        if tone != Tone::Ok {
            // The header text carries the tone through its own colour; mark it.
            v.push(El::Dot(
                (x + pad - s(8)) as f32,
                (y + s(23)) as f32,
                s(3) as f32,
                tone,
                1.0,
            ));
        }
        let mut by = hy;
        let now = now_unix();
        let mut rows: Vec<(String, String, Tone)> = st
            .leases
            .iter()
            .map(|le| {
                let left = le.expires_at.saturating_sub(now) / 60;
                (
                    format!(
                        "{}{}",
                        le.ip,
                        le.label.as_deref().map(|x| format!("（{x}）")).unwrap_or_default()
                    ),
                    match l {
                        Lang::Zh => format!("{} · 剩 {left} 分", le.mac),
                        Lang::En => format!("{} · {left} min left", le.mac),
                        Lang::Ja => format!("{} · 残り {left} 分", le.mac),
                    },
                    Tone::Primary,
                )
            })
            .collect();
        for w in &st.warnings {
            let DhcpWarning::RenewalOverdue { mac, .. } = w;
            rows.push((
                tr(l, "警告", "Warning").into(),
                match l {
                    Lang::Zh => format!("{mac} 應已續約但沒收到封包：可能被防火牆攔截，請允許 nlm-service"),
                    Lang::En => format!("{mac} should have renewed: a firewall may block nlm-service"),
                    Lang::Ja => format!("{mac} は更新済みのはずがパケットが届いていません：ファイアウォールの可能性があります。nlm-service を許可してください"),
                },
                Tone::Caution,
            ));
        }
        if !rows.is_empty() {
            by = seam(&mut v, x, hy, cw, dpi);
            by = value_rows(&mut v, x, by, cw, &rows, dpi, ms) + s(6);
        }
        y = end_card(&mut v, ci, by) + gap;

        // ---- settings cards
        v.push(El::Text(
            Rect::new(x, y, cw, s(22)),
            tr(l, "設定", "Settings").into(),
            Font::BodyStrong,
            Tone::Primary,
        ));
        y += s(30);
        let card = |v: &mut Vec<El<NetHit, Field>>,
                    y: i32,
                    title: &str,
                    status: (String, Tone),
                    rows: &[(String, String, Tone)],
                    dlg: NetDlg| {
            let ci = begin_card(v, x, y, cw);
            let hy = card_header(v, x, y, cw, title, Some(status), dpi);
            let mut by = hy;
            if !rows.is_empty() {
                by = seam(v, x, hy, cw, dpi);
                let ry = value_rows(v, x, by, cw, rows, dpi, ms);
                v.push(El::Subtle(
                    crate::form::row_end_rect(x + cw, by + s(8) + s(15), edit, dpi, ms),
                    NetHit::Edit(dlg),
                    edit.into(),
                    on,
                ));
                by = ry + s(6);
            } else {
                v.push(El::Subtle(
                    crate::form::row_end_rect(x + cw, header_mid(y, hy) - s(15) + s(15), edit, dpi, ms),
                    NetHit::Edit(dlg),
                    edit.into(),
                    on,
                ));
            }
            end_card(v, ci, by) + gap
        };
        let mode = cfg.network.mode;
        y = card(
            &mut v,
            y,
            tr(l, "模式", "Mode"),
            (mode_help(l, mode).into(), Tone::Secondary),
            &[(
                tr(l, "目前", "Current").into(),
                mode_label(l, mode).into(),
                Tone::Primary,
            )],
            NetDlg::Mode,
        );
        let managed = matches!(mode, NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat);
        let sel = self.selected(view, cfg);
        let (adapter, verdict) = match sel {
            Some(a) => {
                let (t, tone, _) = adapter_verdict(l, a, view);
                (format!("{}（{}）", a.name, a.description), (t, tone))
            }
            None => (
                tr(l, "未選擇", "None").to_string(),
                (
                    tr(
                        l,
                        "管理模式需要一張接 NAS 的網卡",
                        "Managed modes need the adapter wired to the NAS",
                    )
                    .into(),
                    Tone::Caution,
                ),
            ),
        };
        y = card(
            &mut v,
            y,
            tr(l, "網卡", "Adapter"),
            verdict,
            &[(tr(l, "使用中", "In use").into(), adapter, Tone::Primary)],
            NetDlg::Adapter,
        );
        if managed {
            let n = &cfg.network;
            let dns = if n.nat_dns.is_empty() {
                tr(l, "沿用對外網卡的 DNS", "The uplink's DNS").to_string()
            } else {
                n.nat_dns.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", ")
            };
            let mut rows = vec![
                (
                    Field::Host.label(l).into(),
                    format!("{}/{}", n.host_address, n.prefix_len),
                    Tone::Primary,
                ),
                (
                    tr(l, "派發範圍", "Range").into(),
                    format!("{} – {}", n.dhcp.range_start, n.dhcp.range_end),
                    Tone::Primary,
                ),
                (
                    Field::Lease.label(l).into(),
                    (n.dhcp.lease_secs / 60).to_string(),
                    Tone::Primary,
                ),
                (
                    tr(l, "只發給固定位址的裝置", "Fixed devices only").into(),
                    if n.dhcp.whitelist_only {
                        tr(l, "開啟", "On")
                    } else {
                        tr(l, "關閉", "Off")
                    }
                    .into(),
                    Tone::Primary,
                ),
            ];
            if mode == NetworkMode::ManagedWithNat {
                rows.push(("DNS".into(), dns, Tone::Primary));
            }
            y = card(
                &mut v,
                y,
                tr(l, "DHCP", "DHCP"),
                (
                    tr(l, "這台電腦配發給 NAS 的位址", "What this PC hands out to the NAS").into(),
                    Tone::Secondary,
                ),
                &rows,
                NetDlg::Dhcp,
            );
            let fixed: Vec<(String, String, Tone)> = n
                .dhcp
                .reservations
                .iter()
                .map(|r| (r.ip.to_string(), format!("{} · {}", r.label, r.mac), Tone::Primary))
                .collect();
            let status = if fixed.is_empty() {
                (
                    tr(
                        l,
                        "尚未設定：NAS 每次可能拿到不同位址",
                        "None: the NAS may get a different address",
                    )
                    .into(),
                    Tone::Caution,
                )
            } else {
                (
                    tr(
                        l,
                        "這些裝置每次都拿到同一個位址",
                        "These devices always get the same address",
                    )
                    .into(),
                    Tone::Secondary,
                )
            };
            let rows = if fixed.is_empty() {
                vec![(
                    tr(l, "固定位址", "Fixed").into(),
                    tr(l, "無", "None").into(),
                    Tone::Muted,
                )]
            } else {
                fixed
            };
            y = card(
                &mut v,
                y,
                tr(l, "固定位址", "Fixed addresses"),
                status,
                &rows,
                NetDlg::Fixed,
            );
        }
        let note = if self.busy {
            Some((
                tr(l, "套用中…（需要系統管理員）", "Applying… (administrator)").to_string(),
                Tone::Caution,
            ))
        } else {
            match (&self.result, &self.error) {
                (_, Some(e)) => Some((e.clone(), Tone::Err)),
                (Some(Err(e)), _) if self.editing.is_none() => Some((e.clone(), Tone::Err)),
                (Some(Ok(steps)), _) if self.editing.is_none() => Some((
                    if steps.is_empty() {
                        tr(l, "已套用，不需要變更", "Applied: nothing to change").to_string()
                    } else {
                        match l {
                            Lang::Zh => format!("已套用 {} 項變更", steps.len()),
                            Lang::En => format!("Applied {} change(s)", steps.len()),
                            Lang::Ja => format!("{} 件の変更を適用しました", steps.len()),
                        }
                    },
                    Tone::Ok,
                )),
                _ => None,
            }
        };
        if let Some((t, tone)) = note {
            v.push(El::Text(Rect::new(x, y, cw, s(20)), t, Font::Caption, tone));
            y += s(28);
        }
        (v, y + s(24))
    }

    fn dialog(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<NetHit, Field>>> {
        let dlg = self.editing?;
        let view = self.view.as_ref()?;
        let d = self.draft.as_ref()?;
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let pad = s(m::CARD_PAD);
        let mut v = Vec::new();
        let title = match dlg {
            NetDlg::Mode => tr(l, "模式", "Mode"),
            NetDlg::Adapter => tr(l, "網卡", "Adapter"),
            NetDlg::Dhcp => "DHCP",
            NetDlg::Fixed => tr(l, "固定位址", "Fixed addresses"),
        };
        let (dr, y0) = begin_dialog(&mut v, panel, s(760), title, dpi);
        let (x, cw) = (dr.x, dr.w);
        let mut y = y0 - s(6);
        let on = self.connected && !self.busy;
        match dlg {
            NetDlg::Mode => {
                for md in MODES {
                    let r = Rect::new(x + pad, y, cw - 2 * pad, s(54));
                    v.push(El::Row(r, NetHit::Mode(md), on));
                    let sel = d.network.mode == md;
                    v.push(El::Glyph(
                        Rect::new(r.x + s(8), r.y + s(16), s(22), s(22)),
                        if sel { '\u{ECCC}' } else { '\u{ECCA}' },
                        12,
                        if sel { Tone::Accent } else { Tone::Secondary },
                    ));
                    v.push(El::Text(
                        Rect::new(r.x + s(40), r.y + s(7), r.w - s(48), s(22)),
                        mode_label(l, md).into(),
                        Font::Body,
                        Tone::Primary,
                    ));
                    v.push(El::Text(
                        Rect::new(r.x + s(40), r.y + s(29), r.w - s(48), s(20)),
                        mode_help(l, md).into(),
                        Font::Caption,
                        Tone::Secondary,
                    ));
                    y += s(58);
                }
            }
            NetDlg::Adapter => {
                let list = candidates(view);
                if list.is_empty() {
                    v.push(El::Text(
                        Rect::new(x + pad, y, cw - 2 * pad, s(20)),
                        tr(l, "沒有可用的有線網卡。", "No wired adapter.").into(),
                        Font::Caption,
                        Tone::Muted,
                    ));
                    y += s(30);
                }
                let current = d.network.interface_id.as_deref().unwrap_or("");
                for a in list {
                    let (verdict, tone, usable) = adapter_verdict(l, a, view);
                    let r = Rect::new(x + pad, y, cw - 2 * pad, s(54));
                    v.push(El::Row(r, NetHit::Adapter(a.if_index), on && usable));
                    let sel = a.guid.eq_ignore_ascii_case(current);
                    v.push(El::Glyph(
                        Rect::new(r.x + s(8), r.y + s(16), s(22), s(22)),
                        if sel { '\u{ECCC}' } else { '\u{ECCA}' },
                        12,
                        if sel { Tone::Accent } else { Tone::Secondary },
                    ));
                    let ips = a.ipv4.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ");
                    v.push(El::Text(
                        Rect::new(r.x + s(40), r.y + s(7), r.w - s(48), s(22)),
                        format!("{}（{}）", a.name, a.description),
                        Font::Body,
                        if usable { Tone::Primary } else { Tone::Muted },
                    ));
                    v.push(El::Text(
                        Rect::new(r.x + s(40), r.y + s(29), r.w - s(48), s(20)),
                        if ips.is_empty() {
                            verdict
                        } else {
                            format!("{ips} · {verdict}")
                        },
                        Font::Caption,
                        tone,
                    ));
                    y += s(58);
                }
            }
            NetDlg::Dhcp => {
                for f in FIELDS {
                    if f == Field::Dns && d.network.mode != NetworkMode::ManagedWithNat {
                        continue;
                    }
                    field_row(&mut v, x, y, cw, f.label(l), f, f.placeholder(l), s(240), dpi);
                    y += s(44);
                }
                let bx = row_label(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "只發給固定位址的裝置", "Fixed devices only"),
                    dpi,
                );
                v.push(El::Toggle(
                    Rect::new(bx, y + s(6), s(40), s(20)),
                    NetHit::Whitelist,
                    d.network.dhcp.whitelist_only,
                    on,
                ));
                y += s(44);
            }
            NetDlg::Fixed => {
                for (i, r) in d.network.dhcp.reservations.iter().enumerate() {
                    v.push(El::Text(
                        Rect::new(x + pad, y + s(6), s(160), s(20)),
                        r.ip.to_string(),
                        Font::Body,
                        Tone::Primary,
                    ));
                    v.push(El::Text(
                        Rect::new(x + pad + s(160), y + s(6), cw - s(360), s(20)),
                        format!("{} · {}", r.label, r.mac),
                        Font::Caption,
                        Tone::Secondary,
                    ));
                    let rm = tr(l, "移除", "Remove");
                    v.push(El::Subtle(
                        crate::form::row_end_rect(x + cw, y + s(15), rm, dpi, ms),
                        NetHit::RemoveReservation(i),
                        rm.into(),
                        on,
                    ));
                    y += s(40);
                }
                let found = self.new_neighbors();
                if !found.is_empty() {
                    v.push(El::Seam(Rect::new(x, y, cw, s(2))));
                    y += s(12);
                    v.push(El::Text(
                        Rect::new(x + pad, y, cw - 2 * pad, s(20)),
                        tr(
                            l,
                            "網卡上看到的裝置（點選加入）",
                            "Devices seen on the adapter (click to add)",
                        )
                        .into(),
                        Font::Caption,
                        Tone::Secondary,
                    ));
                    y += s(28);
                    for (i, n) in found.iter().enumerate().take(6) {
                        let add = tr(l, "加入", "Add");
                        let w = bw(ms, add, dpi);
                        v.push(El::Text(
                            Rect::new(x + pad, y + s(6), cw - 2 * pad - w, s(20)),
                            format!("{} · {}", n.ip, n.mac),
                            Font::Body,
                            Tone::Primary,
                        ));
                        v.push(El::Subtle(
                            crate::form::row_end_rect(x + cw, y + s(15), add, dpi, ms),
                            NetHit::AddNeighbor(i),
                            add.into(),
                            on,
                        ));
                        y += s(40);
                    }
                } else if d.network.dhcp.reservations.is_empty() {
                    v.push(El::Text(
                        Rect::new(x + pad, y, cw - 2 * pad, s(20)),
                        tr(
                            l,
                            "還沒有看到任何裝置：接上 NAS 並開機後再開啟這裡。",
                            "No device seen yet: connect and power on the NAS.",
                        )
                        .into(),
                        Font::Caption,
                        Tone::Muted,
                    ));
                    y += s(30);
                }
            }
        }
        let save = tr(l, "儲存並套用", "Save and apply");
        let cancel = tr(l, "取消", "Cancel");
        // Save (primary, shield) and Cancel, centred under the content (Tor ui-design §6.5).
        let (sr, _) = crate::form::dialog_buttons(
            &mut v,
            x,
            y + s(8),
            cw,
            (NetHit::Save, save, true, on),
            (NetHit::Cancel, cancel, !self.busy),
            dpi,
            ms,
        );
        let (text, tone) = if self.busy {
            (tr(l, "套用中…", "Applying…").to_string(), Tone::Caution)
        } else if let Some(Err(e)) = &self.result {
            (e.clone(), Tone::Err)
        } else if let Err(e) = self.compose() {
            (e, Tone::Err)
        } else {
            (String::new(), Tone::Muted)
        };
        v.push(El::Text(
            Rect::new(x + pad, y + s(14), (sr.x - x - pad - s(8)).max(0), s(20)),
            text,
            Font::Caption,
            tone,
        ));
        y += s(40);
        end_dialog(&mut v, panel, y, dpi);
        Some(v)
    }
}

impl FormPage for NetworkPage {
    type H = NetHit;
    type F = Field;

    fn form(&self) -> &Form<Field> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<Field> {
        &mut self.form
    }

    fn order(&self) -> Vec<Field> {
        if self.editing == Some(NetDlg::Dhcp) {
            FIELDS.to_vec()
        } else {
            Vec::new()
        }
    }

    fn placeholder(&self, f: Field, _ph: &'static str) -> &'static str {
        f.placeholder(self.lang)
    }

    fn modal(&self, panel: Rect, dpi: u32, m: &dyn Measure) -> Option<Vec<El<NetHit, Field>>> {
        self.dialog(panel, dpi, m)
    }

    fn click(&mut self, h: NetHit) {
        match h {
            NetHit::Refresh => self.load(),
            NetHit::Edit(d) => {
                self.draft = self.saved().cloned();
                self.result = None;
                self.error = None;
                self.fill();
                self.editing = Some(d);
            }
            NetHit::Cancel => {
                self.editing = None;
                self.result = None;
            }
            NetHit::Save => match self.compose() {
                Ok(d) if !self.busy => {
                    self.busy = true;
                    self.result = None;
                    self.commands.push(UiCommand::ApplyConfig(
                        Origin::Network,
                        Box::new(ConfigChange::Network(d.network)),
                    ));
                }
                Ok(_) => {}
                Err(e) => self.result = Some(Err(e)),
            },
            NetHit::Mode(md) => {
                if let Some(d) = &mut self.draft {
                    d.network.mode = md;
                }
            }
            NetHit::Adapter(i) => self.select_adapter(i),
            NetHit::Whitelist => {
                if let Some(d) = &mut self.draft {
                    d.network.dhcp.whitelist_only = !d.network.dhcp.whitelist_only;
                }
            }
            NetHit::RemoveReservation(i) => {
                if let Some(d) = &mut self.draft {
                    if i < d.network.dhcp.reservations.len() {
                        d.network.dhcp.reservations.remove(i);
                    }
                }
            }
            NetHit::AddNeighbor(i) => {
                if let Some(n) = self.new_neighbors().get(i).cloned() {
                    self.add_neighbor(&n);
                }
            }
        }
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<NetHit, Field>>, i32) {
        self.build_page(panel, dpi, ms)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nlm_core::net::{IcsRole, NetworkReport};
    use nlm_core::netplan::Journal;
    use nlm_fluent::frame::{ApproxMeasure, Frame};
    use nlm_fluent::theme::Theme;

    fn adapter(name: &str, idx: u32, ip: &str, ics: Option<IcsRole>, gw: bool) -> Adapter {
        Adapter {
            if_index: idx,
            guid: format!("{{{name}}}"),
            name: name.into(),
            description: String::new(),
            mac: Some(format!("02-00-5E-00-00-{idx:02X}")),
            kind: AdapterKind::Ethernet,
            up: true,
            ipv4: if ip.is_empty() {
                vec![]
            } else {
                vec![ip.parse().unwrap()]
            },
            gateways: if gw {
                vec!["198.51.100.1".parse().unwrap()]
            } else {
                vec![]
            },
            dhcp_enabled: gw,
            dns: vec![],
            forwarding: None,
            ics,
            virtual_adapter: false,
        }
    }

    fn view() -> NetView {
        NetView {
            config: AppConfig::default(),
            report: NetworkReport {
                adapters: Ok(vec![
                    adapter("乙太網路", 8, "198.51.100.20/24", Some(IcsRole::Public), true),
                    adapter("10G", 22, "192.168.137.1/24", Some(IcsRole::Private), false),
                ]),
                ics_error: None,
                udp67: Ok(vec![]),
                netnat: Ok(vec![]),
                neighbors: Ok(vec![Neighbor {
                    if_index: 22,
                    ip: "192.168.137.92".parse().unwrap(),
                    mac: "00-08-9B-12-34-56".into(),
                }]),
            },
            journal: Journal::default(),
            dhcp: DhcpStatus::default(),
        }
    }

    #[test]
    fn the_users_setup_in_dialogs() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = NetworkPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Network(Box::new(view())));
        let (els, _) = p.build(panel, 96, &m);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Subtle(_, NetHit::Edit(NetDlg::Mode), _, true))));
        // Mode: managed + internet needs an adapter first.
        p.click(NetHit::Edit(NetDlg::Mode));
        p.click(NetHit::Mode(NetworkMode::ManagedWithNat));
        assert!(p.compose().is_err());
        p.click(NetHit::Adapter(22));
        let d = p.draft.clone().unwrap();
        assert_eq!(d.network.host_address, Ipv4Addr::new(192, 168, 137, 1));
        assert_eq!(p.new_neighbors().len(), 1);
        p.click(NetHit::AddNeighbor(0));
        assert_eq!(
            p.draft.as_ref().unwrap().network.dhcp.reservations[0].ip,
            Ipv4Addr::new(192, 168, 137, 92)
        );
        assert!(p.modal(panel, 96, &m).is_some());
        p.click(NetHit::Save);
        assert!(matches!(
            p.commands.last(),
            Some(UiCommand::ApplyConfig(_, c)) if matches!(&**c, ConfigChange::Network(n) if n.mode == NetworkMode::ManagedWithNat)
        ));
        p.apply(UiEvent::NetworkApplied(Origin::Network, Ok(vec!["+ x".into()])));
        assert!(p.editing.is_none());
        assert_eq!(p.commands.last(), Some(&UiCommand::LoadNetwork));
        // DHCP dialog: a bad lease is refused.
        let mut v = view();
        v.config.network.mode = NetworkMode::ManagedOnly;
        v.config.network.interface_id = Some("{10G}".into());
        p.apply(UiEvent::Network(Box::new(v)));
        p.click(NetHit::Edit(NetDlg::Dhcp));
        p.form.refresh(Field::Lease, "1");
        p.click(NetHit::Save);
        assert!(matches!(p.result, Some(Err(_))));
        p.form.refresh(Field::Lease, "60");
        p.result = None;
        p.click(NetHit::Save);
        assert!(p.busy);
        let t = Theme::new(false, nlm_fluent::theme::Accent::default());
        let mut f = Frame::default();
        p.page_paint(&mut f, panel, 96, &t, &m, None, None);
    }

    #[test]
    fn uplink_is_never_usable() {
        let mut p = NetworkPage::new(Lang::Zh);
        p.apply(UiEvent::Network(Box::new(view())));
        p.click(NetHit::Edit(NetDlg::Mode));
        p.click(NetHit::Mode(NetworkMode::ManagedOnly));
        p.click(NetHit::Adapter(8));
        assert!(p.compose().is_err());
    }

    /// The settings read and a save under way.
    /// Whether `p` is waiting for the answer to a save (for the control center's tests).
    pub(crate) fn is_saving(p: &NetworkPage) -> bool {
        p.busy
    }

    pub(crate) fn saving() -> NetworkPage {
        let mut p = NetworkPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Network(Box::new(view())));
        p.click(NetHit::Edit(NetDlg::Mode));
        p.click(NetHit::Mode(NetworkMode::ManagedWithNat));
        p.click(NetHit::Adapter(22));
        p.click(NetHit::Save);
        assert!(p.busy);
        p
    }

    /// S10: another page's answer to its save is not this page's.
    #[test]
    fn another_pages_answer_is_not_this_pages() {
        let mut p = saving();
        for other in Origin::ALL.into_iter().filter(|o| *o != Origin::Network) {
            p.apply(UiEvent::NetworkApplied(other, Err("another page".into())));
        }
        assert!(p.busy && p.result.is_none());
        p.apply(UiEvent::NetworkApplied(Origin::Network, Err("已取消".into())));
        assert!(!p.busy);
        assert_eq!(p.result, Some(Err("已取消".into())));
    }

    fn texts(p: &NetworkPage, dialog: bool) -> Vec<String> {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let els = if dialog {
            p.modal(panel, 96, &m).unwrap()
        } else {
            p.build(panel, 96, &m).0
        };
        els.into_iter()
            .filter_map(|e| match e {
                El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t),
                _ => None,
            })
            .collect()
    }

    /// I5: every save ends with its own answer, so an error arriving meanwhile is another
    /// request's (or a refresh's, which is not the save): the page goes on applying and then
    /// shows what its save answered.
    #[test]
    fn an_error_is_not_the_answer_to_a_save() {
        let mut p = saving();
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.busy && p.result.is_none() && p.error.is_none());
        let t = texts(&p, true);
        assert!(
            t.iter().any(|x| x == "套用中…") && !t.iter().any(|x| x.contains("pipe")),
            "{t:?}"
        );
        p.apply(UiEvent::NetworkApplied(Origin::Network, Err("已取消".into())));
        assert!(!p.busy);
        assert!(texts(&p, true).iter().any(|x| x == "已取消"));
    }

    /// The first read has no answer but an error when it fails: the page's own kind ends
    /// "loading" with the reason; an error of another request leaves it loading.
    #[test]
    fn a_failed_first_read_is_said_and_only_its_own() {
        let mut p = NetworkPage::new(Lang::Zh);
        p.connected = true;
        p.load();
        for kind in Asked::ALL.into_iter().filter(|k| *k != Asked::Network) {
            p.apply(UiEvent::Error(kind, "another request".into()));
        }
        assert_eq!(texts(&p, false), ["載入中…"]);
        p.apply(UiEvent::Error(Asked::Network, "pipe".into()));
        assert_eq!(texts(&p, false), ["pipe"]);
        p.apply(UiEvent::Network(Box::new(view())));
        assert!(!texts(&p, false).iter().any(|x| x == "pipe"));
    }
}
