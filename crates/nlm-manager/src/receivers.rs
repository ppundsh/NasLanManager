//! Settings areas for receiving notifications (allowed senders, SMTP, Syslog, SNMP traps,
//! webhook) and their retention, in the Windows 11 settings style:
//! cards show the settings as "label  value" rows; "Edit" opens a dialog; a switch in a
//! card's header is saved right away. Receiver changes are applied through UAC
//! (`ConfigChange::Receivers`), retention directly.

use crate::bridge::{Asked, ConfigChange, Origin, ReceiversView, Secrets, UiCommand, UiEvent};
use crate::form::{
    begin_card, begin_dialog, bw, card_header, end_card, end_dialog, field_row, header_mid, row_label, seam,
    value_rows, El, Form, FormPage, Tone,
};
use crate::text::{tr, Lang};
use nlm_core::config::{
    NetworkMode, NtpConfig, RetentionPolicy, SenderAccess, SmtpConfig, SmtpSecurity, SnmpConfig, SyslogConfig,
    TlsSettings, WebhookConfig,
};
use nlm_core::notification::{RetentionReport, Severity};
use nlm_core::smtp::SmtpState;
use nlm_core::usm::{AuthProtocol, PrivProtocol, MIN_PASSWORD};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput as ti;
use nlm_fluent::Rect;

/// Notification counts (for the retention area).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stored {
    pub inbox: i64,
    pub unread: i64,
    pub archived: i64,
}

/// Which area the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Area {
    Senders,
    Smtp,
    Syslog,
    Snmp,
    Webhook,
    /// The time server (NTP).
    Ntp,
    Retention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RField {
    Extra,
    SmtpPort,
    SmtpUser,
    SmtpPassword,
    SyslogPort,
    SnmpPort,
    Community,
    V3User,
    V3AuthPw,
    V3PrivPw,
    WebhookPort,
    Token,
    NtpPort,
    Retention(usize),
}

/// The dialogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dlg {
    Senders,
    Smtp,
    Syslog,
    Snmp,
    Webhook,
    Ntp,
    Retention(usize),
}

/// The SNMP version a configuration accepts: v3 when it has a user and no community.
fn snmp_v3(c: &nlm_core::config::SnmpConfig) -> bool {
    !c.accept_community && c.v3.enabled()
}

/// Switches inside dialogs (they change the draft).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DSw {
    Fixed,
    Local,
    VerifyMac,
    Legacy,
    Auth,
    SyslogTls,
    WebhookTls,
    RequireToken,
    /// SNMPv3: answer engine-discovery probes.
    Discovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RHit {
    Edit(Dlg),
    Save,
    Cancel,
    /// A receiver's on / off switch in its card header (saved right away).
    On(Area),
    Sw(DSw),
    Security(SmtpSecurity),
    Level(Severity),
    Auth(AuthProtocol),
    Priv(PrivProtocol),
    /// SNMP version: false = v1 / v2c (community), true = v3 (user). Only one is accepted.
    SnmpVersion(bool),
    Generate,
    RenewCert,
    /// Retention rule i on / off (saved right away).
    RetOn(usize),
    RetDefaults,
    RunNow,
}

const LEVELS: [Severity; 4] = [Severity::Info, Severity::Notice, Severity::Warning, Severity::Error];

fn level_label(l: Lang, s: Severity) -> &'static str {
    match s {
        Severity::Debug | Severity::Info => tr(l, "資訊", "Info"),
        Severity::Notice => tr(l, "注意", "Notice"),
        Severity::Warning => tr(l, "警告", "Warning"),
        Severity::Error | Severity::Critical => tr(l, "錯誤", "Error"),
    }
}

fn security_label(l: Lang, s: SmtpSecurity) -> &'static str {
    match s {
        SmtpSecurity::None => tr(l, "無（未加密）", "None (plain)"),
        SmtpSecurity::StartTls => "STARTTLS",
        SmtpSecurity::Tls => "SSL/TLS",
    }
}

fn auth_label(a: AuthProtocol) -> &'static str {
    match a {
        AuthProtocol::None => "—",
        AuthProtocol::Md5 => "MD5",
        AuthProtocol::Sha => "SHA",
    }
}

fn priv_label(p: PrivProtocol) -> &'static str {
    match p {
        PrivProtocol::None => "—",
        PrivProtocol::Des => "DES",
        PrivProtocol::Aes => "AES",
    }
}

fn on_off(l: Lang, b: bool) -> &'static str {
    if b {
        tr(l, "開啟", "On")
    } else {
        tr(l, "關閉", "Off")
    }
}

fn set_text(l: Lang, b: bool) -> &'static str {
    if b {
        tr(l, "已設定", "Set")
    } else {
        tr(l, "未設定", "Not set")
    }
}

/// Retention rules: (title, description, unit, range).
fn ret_rule(i: usize, l: Lang) -> (&'static str, &'static str, &'static str, (u32, u32)) {
    match i {
        0 => (
            tr(l, "自動封存已讀通知", "Archive read notifications"),
            tr(
                l,
                "已讀且未釘選的通知，已讀後經過這些天移到封存",
                "Read, unpinned ones move to the archive after",
            ),
            tr(l, "天", "days"),
            RetentionPolicy::DAYS_RANGE,
        ),
        1 => (
            tr(l, "自動刪除封存通知", "Delete archived notifications"),
            tr(
                l,
                "封存且未釘選的通知，封存後經過這些天永久刪除",
                "Archived, unpinned ones are deleted after",
            ),
            tr(l, "天", "days"),
            RetentionPolicy::DAYS_RANGE,
        ),
        _ => (
            tr(l, "通知數量上限", "Maximum stored notifications"),
            tr(
                l,
                "超過時先刪最舊的封存通知，再刪最舊的已讀通知；未讀與釘選不受影響",
                "Over it the oldest archived, then read ones go; unread and pinned stay",
            ),
            tr(l, "則", "items"),
            RetentionPolicy::MAX_RANGE,
        ),
    }
}

fn ret_get(p: &RetentionPolicy, i: usize) -> Option<u32> {
    match i {
        0 => p.archive_read_after_days,
        1 => p.delete_archived_after_days,
        _ => p.max_notifications,
    }
}

fn ret_set(p: &mut RetentionPolicy, i: usize, v: Option<u32>) {
    match i {
        0 => p.archive_read_after_days = v,
        1 => p.delete_archived_after_days = v,
        _ => p.max_notifications = v,
    }
}

fn group(v: u32) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn parse_port(text: &str, l: Lang) -> Result<u16, String> {
    match text.trim().parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err(tr(l, "埠需為 1–65535", "The port must be 1–65535").into()),
    }
}

fn parse_ips(text: &str, l: Lang) -> Result<Vec<std::net::Ipv4Addr>, String> {
    text.split([',', ' '])
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse()
                .map_err(|_| tr(l, "不是有效的 IPv4 位址", "Not a valid IPv4 address").to_string())
        })
        .collect()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The saved receiver settings, as one value.
#[derive(Debug, Clone, PartialEq, Default)]
struct Draft {
    smtp: SmtpConfig,
    syslog: SyslogConfig,
    snmp: SnmpConfig,
    webhook: WebhookConfig,
    ntp: NtpConfig,
    senders: SenderAccess,
    tls: TlsSettings,
}

pub struct ReceiversPage {
    lang: Lang,
    pub area: Area,
    recv: Option<ReceiversView>,
    policy: Option<RetentionPolicy>,
    report: Option<RetentionReport>,
    /// Last value of each retention rule while it was on.
    remembered: [u32; 3],
    draft: Draft,
    editing: Option<Dlg>,
    form: Form<RField>,
    busy: bool,
    cert_busy: bool,
    cert_result: Option<Result<String, String>>,
    result: Option<Result<Vec<String>, String>>,
    error: Option<String>,
    pub connected: bool,
    pub stored: Stored,
    pub commands: Vec<UiCommand>,
}

impl ReceiversPage {
    pub fn new(lang: Lang) -> Self {
        let d = RetentionPolicy::default();
        Self {
            lang,
            area: Area::Smtp,
            recv: None,
            policy: None,
            report: None,
            remembered: [0, 1, 2].map(|i| ret_get(&d, i).unwrap_or(30)),
            draft: Draft::default(),
            editing: None,
            form: Form::default(),
            busy: false,
            cert_busy: false,
            cert_result: None,
            result: None,
            error: None,
            connected: false,
            stored: Stored::default(),
            commands: Vec::new(),
        }
    }

    pub fn loaded(&self) -> bool {
        self.policy.is_some() && self.recv.is_some()
    }

    pub fn load(&mut self) {
        self.commands.push(UiCommand::LoadRetention);
        self.commands.push(UiCommand::LoadReceivers);
    }

    fn saved(&self) -> Option<Draft> {
        self.recv.as_ref().map(|v| Draft {
            smtp: v.smtp.clone(),
            syslog: v.syslog,
            snmp: v.snmp.clone(),
            webhook: v.webhook,
            ntp: v.ntp,
            senders: v.senders.clone(),
            tls: v.tls,
        })
    }

    /// Fills the dialog's boxes from the draft.
    fn fill(&mut self) {
        use RField::*;
        let d = self.draft.clone();
        let f = &mut self.form;
        let digits = ti::digit_char;
        let extra = d
            .senders
            .extra
            .iter()
            .map(|ip| ip.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        f.set(Extra, &extra, 300, ti::ipv4_list_char, false);
        f.set(SmtpPort, &d.smtp.port.to_string(), 5, digits, false);
        f.set(SmtpUser, &d.smtp.username, 64, ti::any_char, false);
        f.set(SmtpPassword, "", 128, ti::any_char, true);
        f.set(SyslogPort, &d.syslog.port.to_string(), 5, digits, false);
        f.set(SnmpPort, &d.snmp.port.to_string(), 5, digits, false);
        f.set(Community, &d.snmp.community, 64, ti::any_char, false);
        f.set(V3User, &d.snmp.v3.user, 32, ti::any_char, false);
        f.set(V3AuthPw, "", 128, ti::any_char, true);
        f.set(V3PrivPw, "", 128, ti::any_char, true);
        f.set(WebhookPort, &d.webhook.port.to_string(), 5, digits, false);
        f.set(Token, "", 128, ti::any_char, true);
        f.set(NtpPort, &d.ntp.port.to_string(), 5, digits, false);
        for (field, def) in [
            (SmtpPort, d.smtp.security.usual_port().to_string()),
            (SyslogPort, "514".to_string()),
            (SnmpPort, "162".to_string()),
            (Community, "public".to_string()),
            (WebhookPort, "8088".to_string()),
            (NtpPort, "123".to_string()),
        ] {
            f.set_default(field, &def);
        }
        let p = self.policy.unwrap_or_default();
        let defaults = RetentionPolicy::default();
        for i in 0..3 {
            let v = ret_get(&p, i).unwrap_or(self.remembered[i]);
            f.set(Retention(i), &v.to_string(), 8, digits, false);
            f.set_default(Retention(i), &ret_get(&defaults, i).unwrap_or(v).to_string());
        }
    }

    fn typed(&self, f: RField) -> Option<Option<String>> {
        let t = self.form.text(f);
        (!t.is_empty()).then_some(Some(t))
    }

    /// The dialog's values written into a copy of the saved settings, or why they cannot be.
    fn compose(&self, dlg: Dlg) -> Result<Draft, String> {
        use RField::*;
        let l = self.lang;
        let mut d = self
            .saved()
            .ok_or_else(|| tr(l, "尚未載入", "Not loaded yet").to_string())?;
        let t = |f| self.form.text(f).trim().to_string();
        let st = self.recv.as_ref();
        match dlg {
            Dlg::Senders => {
                d.senders = self.draft.senders.clone();
                d.senders.extra = parse_ips(&t(Extra), l)?;
            }
            Dlg::Smtp => {
                d.smtp = self.draft.smtp.clone();
                d.tls = self.draft.tls;
                d.smtp.port = parse_port(&t(SmtpPort), l)?;
                d.smtp.username = t(SmtpUser);
                if d.smtp.require_auth {
                    if d.smtp.username.is_empty() {
                        return Err(tr(l, "請輸入帳號", "Enter a user name").into());
                    }
                    let set = st.is_some_and(|r| r.smtp_status.password_set);
                    if !set && self.form.text(SmtpPassword).is_empty() {
                        return Err(tr(l, "請輸入密碼", "Enter a password").into());
                    }
                }
            }
            Dlg::Syslog => {
                d.syslog = self.draft.syslog;
                d.syslog.port = parse_port(&t(SyslogPort), l)?;
            }
            Dlg::Snmp => {
                d.snmp.port = parse_port(&t(SnmpPort), l)?;
                d.snmp.min_severity = self.draft.snmp.min_severity;
                // One version only: the other one is turned off.
                if self.draft.snmp.accept_community {
                    d.snmp.accept_community = true;
                    d.snmp.community = t(Community);
                    d.snmp.v3.user.clear();
                    if d.snmp.community.is_empty() {
                        return Err(tr(l, "請輸入 community", "Enter a community").into());
                    }
                } else {
                    d.snmp.accept_community = false;
                    d.snmp.v3 = self.draft.snmp.v3.clone();
                    d.snmp.v3.user = t(V3User);
                    if d.snmp.v3.user.is_empty() {
                        return Err(tr(l, "請輸入使用者", "Enter a user").into());
                    }
                    if d.snmp.v3.user.len() > 32 {
                        return Err(tr(l, "使用者最多 32 個位元組", "The user is at most 32 bytes").into());
                    }
                    let v3 = st.and_then(|r| r.snmp_status.v3.as_ref());
                    for (field, needed, set) in [
                        (
                            V3AuthPw,
                            d.snmp.v3.auth != AuthProtocol::None,
                            v3.is_some_and(|v| v.auth_set),
                        ),
                        (
                            V3PrivPw,
                            d.snmp.v3.auth != AuthProtocol::None && d.snmp.v3.privacy != PrivProtocol::None,
                            v3.is_some_and(|v| v.priv_set),
                        ),
                    ] {
                        let typed = self.form.text(field);
                        if !typed.is_empty() && typed.chars().count() < MIN_PASSWORD {
                            return Err(tr(l, "密碼至少 8 個字元", "Passwords need 8+ characters").into());
                        }
                        if needed && !d.snmp.v3.user.is_empty() && !set && typed.is_empty() {
                            return Err(tr(l, "請輸入密碼", "Enter the password").into());
                        }
                    }
                }
            }
            Dlg::Webhook => {
                d.webhook = self.draft.webhook;
                d.webhook.port = parse_port(&t(WebhookPort), l)?;
                let typed = self.form.text(Token);
                if !typed.is_empty() && nlm_core::token::token_issue(&typed).is_some() {
                    return Err(tr(
                        l,
                        "權杖至少 16 個字元，不含空白",
                        "The token needs 16+ characters, no spaces",
                    )
                    .into());
                }
                let set = st.is_some_and(|r| r.webhook_status.token_set == Some(true));
                if d.webhook.enabled && d.webhook.require_token && !set && typed.is_empty() {
                    return Err(tr(l, "請輸入或產生權杖", "Enter or generate a token").into());
                }
            }
            Dlg::Ntp => {
                d.ntp = self.draft.ntp;
                d.ntp.port = parse_port(&t(NtpPort), l)?;
            }
            Dlg::Retention(_) => {}
        }
        Self::check(&d, l)?;
        Ok(d)
    }

    /// Conflicts between receivers.
    fn check(d: &Draft, l: Lang) -> Result<(), String> {
        if d.smtp.enabled && d.syslog.enabled && d.smtp.port == d.syslog.port {
            return Err(tr(
                l,
                "SMTP 與 Syslog 不能用同一個埠",
                "SMTP and syslog cannot share a port",
            )
            .into());
        }
        if d.syslog.enabled && !d.syslog.tls && d.snmp.enabled && d.syslog.port == d.snmp.port {
            return Err(tr(
                l,
                "Syslog 與 SNMP 不能用同一個 UDP 埠",
                "Syslog and SNMP cannot share a UDP port",
            )
            .into());
        }
        if d.snmp.enabled && !d.snmp.accept_community && !d.snmp.v3.enabled() {
            return Err(tr(
                l,
                "SNMP：請開啟 v1/v2c 或設定 v3 使用者",
                "SNMP: accept v1/v2c or set a v3 user",
            )
            .into());
        }
        if d.webhook.enabled
            && [(d.smtp.enabled, d.smtp.port), (d.syslog.enabled, d.syslog.port)]
                .iter()
                .any(|(on, p)| *on && *p == d.webhook.port)
        {
            return Err(tr(
                l,
                "Webhook 不能與 SMTP 或 Syslog 用同一個埠",
                "The webhook cannot share a port",
            )
            .into());
        }
        // UDP ports: the time server, syslog (without TLS) and SNMP.
        if d.ntp.enabled
            && [
                (d.syslog.enabled && !d.syslog.tls, d.syslog.port),
                (d.snmp.enabled, d.snmp.port),
            ]
            .iter()
            .any(|(on, p)| *on && *p == d.ntp.port)
        {
            return Err(tr(
                l,
                "時間服務不能與 Syslog 或 SNMP 用同一個 UDP 埠",
                "The time server cannot share a UDP port with syslog or SNMP",
            )
            .into());
        }
        let on = d.smtp.enabled || d.syslog.enabled || d.snmp.enabled || d.webhook.enabled || d.ntp.enabled;
        if on && !d.senders.fixed_devices && d.senders.extra.is_empty() && !d.senders.allow_local {
            return Err(tr(l, "沒有任何允許的傳送者", "No sender is allowed").into());
        }
        Ok(())
    }

    fn send(&mut self, d: Draft, secrets: Secrets) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.result = None;
        self.commands.push(UiCommand::ApplyConfig(
            Origin::Receivers,
            Box::new(ConfigChange::Receivers {
                smtp: d.smtp,
                syslog: d.syslog,
                snmp: d.snmp,
                webhook: d.webhook,
                ntp: d.ntp,
                senders: d.senders,
                tls: d.tls,
                secrets,
            }),
        ));
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Retention(p) => {
                for i in 0..3 {
                    if let Some(v) = ret_get(&p, i) {
                        self.remembered[i] = v;
                    }
                }
                self.policy = Some(p);
            }
            UiEvent::RetentionApplied(r) => {
                self.report = Some(r);
                self.error = None;
            }
            UiEvent::Receivers(v) => self.recv = Some(*v),
            UiEvent::SmtpStatus(st) => {
                if let Some(v) = &mut self.recv {
                    v.smtp_status = st;
                }
            }
            UiEvent::SyslogStatus(st) => {
                if let Some(v) = &mut self.recv {
                    v.syslog_status = st;
                }
            }
            UiEvent::SnmpStatus(st) => {
                if let Some(v) = &mut self.recv {
                    v.snmp_status = st;
                }
            }
            UiEvent::WebhookStatus(st) => {
                if let Some(v) = &mut self.recv {
                    v.webhook_status = st;
                }
            }
            UiEvent::NtpStatus(st) => {
                if let Some(v) = &mut self.recv {
                    v.ntp_status = st;
                }
            }
            UiEvent::NetworkApplied(o, r) if o == Origin::Receivers && self.busy => {
                self.busy = false;
                if r.is_ok() {
                    self.editing = None;
                }
                self.result = Some(r);
                self.commands.push(UiCommand::LoadReceivers);
            }
            UiEvent::CertificateRenewed(r) => {
                self.cert_busy = false;
                self.cert_result = Some(r);
                self.commands.push(UiCommand::LoadReceivers);
            }
            // Reads and retention requests fail through this; a save and a new certificate
            // have answers of their own on every path, so no error ends their wait.
            UiEvent::Error(Asked::Receivers | Asked::Retention, e) => self.error = Some(e),
            _ => {}
        }
    }

    fn on(&self) -> bool {
        self.connected && self.recv.is_some()
    }

    /// The status line of a receiver.
    fn status(&self, a: Area) -> (String, Tone) {
        let l = self.lang;
        let Some(v) = &self.recv else {
            return (tr(l, "載入中…", "Loading…").into(), Tone::Muted);
        };
        let (st, extra) = match a {
            Area::Smtp => (
                &v.smtp_status.state,
                Some((v.smtp_status.listen.clone(), v.smtp_status.received, 0u64)),
            ),
            Area::Syslog => (
                &v.syslog_status.state,
                Some((
                    v.syslog_status.listen.clone(),
                    v.syslog_status.received,
                    v.syslog_status.filtered + v.syslog_status.rate_limited,
                )),
            ),
            Area::Snmp => (
                &v.snmp_status.state,
                Some((
                    v.snmp_status.listen.clone(),
                    v.snmp_status.received,
                    v.snmp_status.filtered + v.snmp_status.rate_limited,
                )),
            ),
            Area::Webhook => (
                &v.webhook_status.state,
                Some((
                    v.webhook_status.listen.clone(),
                    v.webhook_status.received,
                    v.webhook_status.refused,
                )),
            ),
            Area::Ntp => (
                &v.ntp_status.state,
                Some((
                    v.ntp_status.listen.clone(),
                    v.ntp_status.received,
                    v.ntp_status.filtered + v.ntp_status.rate_limited,
                )),
            ),
            _ => return (String::new(), Tone::Muted),
        };
        match st {
            SmtpState::Off => (tr(l, "已關閉", "Off").into(), Tone::Muted),
            SmtpState::NotManaged => (
                tr(
                    l,
                    "直連網路需為「僅管理」或「管理＋上網」才會接收",
                    "Receives only while the direct link is managed",
                )
                .into(),
                Tone::Caution,
            ),
            SmtpState::NeedsPassword => (
                tr(
                    l,
                    "需要帳號密碼，但尚未設定密碼",
                    "Logins required but no password is set",
                )
                .into(),
                Tone::Caution,
            ),
            SmtpState::Waiting(e) => (format!("{}{e}", tr(l, "等待中：", "Waiting: ")), Tone::Caution),
            SmtpState::Listening => {
                let (listen, received, skipped) = extra.unwrap_or_default();
                let listen = listen.unwrap_or_else(|| "-".into());
                // SMTP: the most useful problem is a TLS mismatch with the NAS.
                if a == Area::Smtp {
                    if let Some(e) = v
                        .smtp_status
                        .last_error
                        .as_deref()
                        .filter(|e| e.contains("TLS on a plain port"))
                    {
                        let ip = e.split(':').next().unwrap_or("");
                        return (
                            match l {
                                Lang::Zh => format!("{ip} 用 SSL/TLS 連線，但這裡設為未加密：請把兩邊設成一樣"),
                                Lang::En => format!("{ip} used SSL/TLS but this receiver is plain: make both the same"),
                                Lang::Ja => format!("{ip} は SSL/TLS で接続しましたが、こちらは暗号化なしの設定です：両方を同じにしてください"),
                            },
                            Tone::Caution,
                        );
                    }
                }
                let text = match (a, l) {
                    (Area::Ntp, Lang::Zh) => format!("回應中：{listen}，已回應 {received} 次"),
                    (Area::Ntp, Lang::En) => format!("Answering on {listen}, {received} answered"),
                    (Area::Ntp, Lang::Ja) => format!("応答中：{listen}、{received} 回応答"),
                    (Area::Smtp, Lang::Zh) => format!("接收中：{listen}，已收 {received} 封"),
                    (Area::Webhook, Lang::Zh) => format!("接收中：{listen}，已收 {received} 則，拒絕 {skipped} 次"),
                    (_, Lang::Zh) => format!("接收中：{listen}，已收 {received} 則，略過 {skipped} 則"),
                    (_, Lang::En) => format!("Listening on {listen}, {received} received"),
                    (Area::Smtp, Lang::Ja) => format!("受信中：{listen}、{received} 通受信"),
                    (Area::Webhook, Lang::Ja) => format!("受信中：{listen}、{received} 件受信、拒否 {skipped} 回"),
                    (_, Lang::Ja) => format!("受信中：{listen}、{received} 件受信、スキップ {skipped} 件"),
                };
                // SNMPv3 discovery probes reached us: the NAS can at least talk to this PC.
                let probes = if a == Area::Snmp {
                    v.snmp_status.v3.as_ref().map_or(0, |x| x.discovery)
                } else {
                    0
                };
                let text = match (probes, l) {
                    (0, _) => text,
                    (n, Lang::En) => format!("{text}, {n} discovery probes"),
                    (n, Lang::Ja) => format!("{text}、探索 {n} 回"),
                    (n, Lang::Zh) => format!("{text}，探索 {n} 次"),
                };
                // Refused messages (wrong address, user, password…) with the latest reason:
                // something arrived but was not accepted.
                let refused = match a {
                    Area::Syslog => Some((v.syslog_status.refused, v.syslog_status.last_refused.as_deref())),
                    Area::Snmp => Some((v.snmp_status.refused, v.snmp_status.last_refused.as_deref())),
                    Area::Ntp => Some((v.ntp_status.refused, v.ntp_status.last_refused.as_deref())),
                    _ => None,
                };
                if let Some((n, last)) = refused.filter(|r| r.0 > 0) {
                    let last = last.unwrap_or("-");
                    let text = match l {
                        Lang::Zh => format!("{text}，拒絕 {n} 次（最後一次：{last}）"),
                        Lang::En => format!("{text}, {n} refused (last: {last})"),
                        Lang::Ja => format!("{text}、拒否 {n} 回（最後：{last}）"),
                    };
                    return (text, Tone::Caution);
                }
                (text, Tone::Ok)
            }
        }
    }

    /// Status lines for the Settings list (receivers only).
    pub fn summaries(&self) -> Vec<(Area, (String, Tone))> {
        if self.recv.is_none() {
            return Vec::new();
        }
        [Area::Smtp, Area::Syslog, Area::Snmp, Area::Webhook, Area::Ntp]
            .into_iter()
            .map(|a| (a, self.status(a)))
            .collect()
    }

    /// The direct link's host address, when it is managed (where the NAS sends to).
    fn host(&self) -> Option<std::net::Ipv4Addr> {
        let v = self.recv.as_ref()?;
        matches!(v.mode, NetworkMode::ManagedOnly | NetworkMode::ManagedWithNat).then_some(v.host)
    }

    /// A card with a header (title, status, optional switch), rows and an Edit button.
    #[allow(clippy::too_many_arguments)]
    fn card(
        &self,
        v: &mut Vec<El<RHit, RField>>,
        x: i32,
        y: i32,
        cw: i32,
        title: &str,
        status: Option<(String, Tone)>,
        switch: Option<(RHit, bool)>,
        rows: &[(String, String, Tone)],
        edit: Option<Dlg>,
        dpi: u32,
        ms: &dyn Measure,
    ) -> i32 {
        let s = |n| scale(n, dpi);
        let ci = begin_card(v, x, y, cw);
        let hy = card_header(v, x, y, cw, title, status, dpi);
        if let Some((hit, state)) = switch {
            v.push(El::Toggle(
                crate::form::toggle_rect(x + cw, header_mid(y, hy), dpi),
                hit,
                state,
                self.on() && !self.busy,
            ));
        }
        let mut by = hy;
        if !rows.is_empty() {
            by = seam(v, x, hy, cw, dpi);
            let ry = value_rows(v, x, by, cw, rows, dpi, ms);
            if let Some(d) = edit {
                let label = tr(self.lang, "編輯", "Edit");
                v.push(El::Subtle(
                    crate::form::row_end_rect(x + cw, by + s(8) + s(15), label, dpi, ms),
                    RHit::Edit(d),
                    label.into(),
                    self.on() && self.editing.is_none() && !self.busy,
                ));
            }
            by = ry + s(6);
        }
        end_card(v, ci, by)
    }

    /// A note under the cards (what to set on the NAS, results).
    /// A line of help below a card; long text wraps.
    #[allow(clippy::too_many_arguments)]
    fn note(
        v: &mut Vec<El<RHit, RField>>,
        x: i32,
        y: i32,
        cw: i32,
        text: String,
        tone: Tone,
        dpi: u32,
        ms: &dyn Measure,
    ) -> i32 {
        let lines = crate::form::para_lines(ms, &text, Font::Caption, cw);
        let h = scale(18, dpi) * lines + scale(2, dpi);
        v.push(El::Para(Rect::new(x, y, cw, h), text, Font::Caption, tone));
        y + h + scale(6, dpi)
    }

    /// Segmented choice (Tor ui-design §6.2), centred on the row's 32 px line.
    #[allow(clippy::too_many_arguments)]
    fn segments(
        v: &mut Vec<El<RHit, RField>>,
        x: i32,
        y: i32,
        items: &[(RHit, &str, bool)],
        enabled: bool,
        dpi: u32,
        ms: &dyn Measure,
    ) {
        crate::form::segments(v, x, y + scale(2, dpi), items, enabled, dpi, ms);
    }

    fn build_area(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<RHit, RField>>, i32) {
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let gap = s(m::CARD_GAP).max(s(12));
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let saved = self.saved().unwrap_or_default();
        let host = self.host();
        let not_managed = tr(
            l,
            "先在「直連網路」選擇「僅管理」或「管理＋上網」並套用，NAS 才能送到這台電腦。",
            "First set the direct link to a managed mode, so the NAS can reach this PC.",
        );
        match self.area {
            Area::Senders => {
                let r = self.recv.as_ref();
                let fixed = r
                    .map(|r| {
                        r.reservations
                            .iter()
                            .map(|x| format!("{}（{}）", x.ip, x.label))
                            .collect::<Vec<_>>()
                            .join("、")
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| tr(l, "沒有固定 IP 的裝置", "No fixed devices").into());
                let extra = if saved.senders.extra.is_empty() {
                    tr(l, "無", "None").to_string()
                } else {
                    saved
                        .senders
                        .extra
                        .iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let rows = [
                    (
                        tr(l, "固定 IP 的裝置", "Fixed devices").to_string(),
                        if saved.senders.fixed_devices {
                            fixed
                        } else {
                            on_off(l, false).into()
                        },
                        Tone::Primary,
                    ),
                    (
                        tr(l, "其他允許的 IP", "Other addresses").to_string(),
                        extra,
                        Tone::Primary,
                    ),
                    (
                        tr(l, "核對 MAC 位址", "Check MAC addresses").to_string(),
                        on_off(l, saved.senders.verify_mac).into(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "允許這台電腦（測試用）", "Allow this PC (tests)").to_string(),
                        on_off(l, saved.senders.allow_local).into(),
                        Tone::Primary,
                    ),
                ];
                y = self.card(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "允許的傳送者", "Allowed senders"),
                    Some((
                        tr(
                            l,
                            "只接受這些裝置送來的通知；其他連線會被拒絕並記錄。",
                            "Only these may send; others are refused.",
                        )
                        .into(),
                        Tone::Secondary,
                    )),
                    None,
                    &rows,
                    Some(Dlg::Senders),
                    dpi,
                    ms,
                ) + gap;
                if let Some(r) = self.recv.as_ref() {
                    let refused = r.smtp_status.refused + r.syslog_status.refused;
                    let last = r
                        .smtp_status
                        .last_refused
                        .as_ref()
                        .or(r.syslog_status.last_refused.as_ref());
                    let (text, tone) = match (refused, last) {
                        (0, _) => (
                            tr(l, "尚未拒絕任何連線。", "No connection refused so far.").into(),
                            Tone::Muted,
                        ),
                        (n, Some(last)) => (
                            match l {
                                Lang::Zh => format!("已拒絕 {n} 次，最近一次：{last}"),
                                Lang::En => format!("{n} refused, last: {last}"),
                                Lang::Ja => format!("{n} 回拒否、最後：{last}"),
                            },
                            Tone::Caution,
                        ),
                        (n, None) => (format!("{n}"), Tone::Caution),
                    };
                    y = Self::note(&mut v, x, y, cw, text, tone, dpi, ms);
                }
            }
            Area::Smtp => {
                let set = self.recv.as_ref().is_some_and(|r| r.smtp_status.password_set);
                let mut rows = vec![
                    (
                        tr(l, "埠", "Port").to_string(),
                        saved.smtp.port.to_string(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "安全連線", "Encryption").to_string(),
                        security_label(l, saved.smtp.security).into(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "允許舊式加密", "Allow old TLS").to_string(),
                        on_off(l, saved.tls.allow_legacy).into(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "需要帳號密碼", "Login required").to_string(),
                        on_off(l, saved.smtp.require_auth).into(),
                        Tone::Primary,
                    ),
                ];
                if saved.smtp.require_auth {
                    rows.push((tr(l, "帳號", "User").into(), saved.smtp.username.clone(), Tone::Primary));
                    rows.push((tr(l, "密碼", "Password").into(), set_text(l, set).into(), Tone::Primary));
                }
                y = self.card(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "電子郵件（SMTP）", "E-mail (SMTP)"),
                    Some(self.status(Area::Smtp)),
                    Some((RHit::On(Area::Smtp), saved.smtp.enabled)),
                    &rows,
                    Some(Dlg::Smtp),
                    dpi,
                    ms,
                ) + gap;
                y = self.cert_card(&mut v, x, y, cw, dpi, ms) + gap;
                let sec = match saved.smtp.security {
                    SmtpSecurity::None => tr(l, "無", "none"),
                    other => security_label(l, other),
                };
                let hint = match (host, l) {
                    (Some(h), Lang::Zh) => format!(
                        "NAS 端：通知中心新增 SMTP 服務，伺服器 {h}、埠 {}、安全連線「{sec}」，{}。",
                        saved.smtp.port,
                        if saved.smtp.require_auth {
                            "填上面的帳號密碼"
                        } else {
                            "帳號密碼可隨意填"
                        }
                    ),
                    (Some(h), Lang::En) => format!(
                        "On the NAS: add an SMTP service, server {h}, port {}, encryption {sec}.",
                        saved.smtp.port
                    ),
                    (Some(h), Lang::Ja) => format!(
                        "NAS 側：通知センターに SMTP サービスを追加し、サーバー {h}、ポート {}、暗号化「{sec}」、{}。",
                        saved.smtp.port,
                        if saved.smtp.require_auth {
                            "上のユーザー名とパスワードを入力"
                        } else {
                            "ユーザー名とパスワードは任意"
                        }
                    ),
                    (None, _) => not_managed.into(),
                };
                y = Self::note(&mut v, x, y, cw, hint, Tone::Muted, dpi, ms);
            }
            Area::Syslog => {
                let rows = [
                    (
                        tr(l, "埠（UDP 與 TCP）", "Port (UDP and TCP)").to_string(),
                        saved.syslog.port.to_string(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "只收這個嚴重度以上", "Minimum severity").to_string(),
                        level_label(l, saved.syslog.min_severity).into(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "TLS（只用 TCP，RFC 5425）", "TLS (TCP only, RFC 5425)").to_string(),
                        on_off(l, saved.syslog.tls).into(),
                        Tone::Primary,
                    ),
                ];
                y = self.card(
                    &mut v,
                    x,
                    y,
                    cw,
                    "Syslog",
                    Some(self.status(Area::Syslog)),
                    Some((RHit::On(Area::Syslog), saved.syslog.enabled)),
                    &rows,
                    Some(Dlg::Syslog),
                    dpi,
                    ms,
                ) + gap;
                let hint = match (host, l) {
                    (Some(h), Lang::Zh) => format!(
                        "NAS 端：控制台 → 系統記錄 → Syslog 用戶端管理，伺服器 {h}、埠 {}，UDP 或 TCP 皆可。",
                        saved.syslog.port
                    ),
                    (Some(h), Lang::En) => format!(
                        "On the NAS: System Logs → Syslog Client Management, server {h}, port {}.",
                        saved.syslog.port
                    ),
                    (Some(h), Lang::Ja) => format!(
                        "NAS 側：コントロールパネル → システムログ → Syslog クライアント管理で、サーバー {h}、ポート {}（UDP・TCP どちらでも可）。",
                        saved.syslog.port
                    ),
                    (None, _) => not_managed.into(),
                };
                y = Self::note(&mut v, x, y, cw, hint, Tone::Muted, dpi, ms);
            }
            Area::Snmp => {
                let v3 = self.recv.as_ref().and_then(|r| r.snmp_status.v3.clone());
                let is_v3 = snmp_v3(&saved.snmp);
                let mut rows = vec![
                    (
                        tr(l, "埠（UDP）", "Port (UDP)").to_string(),
                        saved.snmp.port.to_string(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "版本", "Version").to_string(),
                        if is_v3 { "SNMPv3" } else { "SNMP v1／v2c" }.to_string(),
                        Tone::Primary,
                    ),
                ];
                if is_v3 {
                    rows.push((
                        tr(l, "使用者", "User").to_string(),
                        saved.snmp.v3.user.clone(),
                        Tone::Primary,
                    ));
                    rows.push((
                        tr(l, "驗證", "Authentication").to_string(),
                        format!(
                            "{}{}",
                            auth_label(saved.snmp.v3.auth),
                            if saved.snmp.v3.auth != AuthProtocol::None {
                                format!("（{}）", set_text(l, v3.as_ref().is_some_and(|v| v.auth_set)))
                            } else {
                                String::new()
                            }
                        ),
                        Tone::Primary,
                    ));
                    rows.push((
                        tr(l, "加密", "Privacy").to_string(),
                        format!(
                            "{}{}",
                            priv_label(saved.snmp.v3.privacy),
                            if saved.snmp.v3.privacy != PrivProtocol::None {
                                format!("（{}）", set_text(l, v3.as_ref().is_some_and(|v| v.priv_set)))
                            } else {
                                String::new()
                            }
                        ),
                        Tone::Primary,
                    ));
                } else {
                    rows.push(("Community".to_string(), saved.snmp.community.clone(), Tone::Primary));
                }
                rows.push((
                    tr(l, "只收這個嚴重度以上", "Minimum severity").to_string(),
                    level_label(l, saved.snmp.min_severity).into(),
                    Tone::Primary,
                ));
                y = self.card(
                    &mut v,
                    x,
                    y,
                    cw,
                    "SNMP Trap",
                    Some(self.status(Area::Snmp)),
                    Some((RHit::On(Area::Snmp), saved.snmp.enabled)),
                    &rows,
                    Some(Dlg::Snmp),
                    dpi,
                    ms,
                ) + gap;
                let hint = match (host, l) {
                    (Some(h), Lang::Zh) => format!(
                        "NAS 端：控制台 → SNMP，Trap 位址 {h}、{}；埠 {} 為接收 Trap 用。",
                        if snmp_v3(&saved.snmp) {
                            "版本 SNMP V3（設定同上）"
                        } else {
                            "版本 V1 或 V2、community 同上"
                        },
                        saved.snmp.port
                    ),
                    (Some(h), Lang::En) => format!(
                        "On the NAS: Control Panel → SNMP, trap address {h}, port {}.",
                        saved.snmp.port
                    ),
                    (Some(h), Lang::Ja) => format!(
                        "NAS 側：コントロールパネル → SNMP で、Trap アドレス {h}、{}。ポート {} で Trap を受信します。",
                        if snmp_v3(&saved.snmp) {
                            "バージョン SNMP V3（設定は上と同じ）"
                        } else {
                            "バージョン V1 または V2、コミュニティは上と同じ"
                        },
                        saved.snmp.port
                    ),
                    (None, _) => not_managed.into(),
                };
                y = Self::note(&mut v, x, y, cw, hint, Tone::Muted, dpi, ms);
            }
            Area::Webhook => {
                let token_set = self
                    .recv
                    .as_ref()
                    .is_some_and(|r| r.webhook_status.token_set == Some(true));
                let rows = [
                    (
                        tr(l, "埠（TCP）", "Port (TCP)").to_string(),
                        saved.webhook.port.to_string(),
                        Tone::Primary,
                    ),
                    ("HTTPS".to_string(), on_off(l, saved.webhook.tls).into(), Tone::Primary),
                    (
                        tr(l, "需要權杖", "Token required").to_string(),
                        on_off(l, saved.webhook.require_token).into(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "權杖", "Token").to_string(),
                        set_text(l, token_set).into(),
                        Tone::Primary,
                    ),
                    (
                        tr(l, "只收這個嚴重度以上", "Minimum severity").to_string(),
                        level_label(l, saved.webhook.min_severity).into(),
                        Tone::Primary,
                    ),
                ];
                y = self.card(
                    &mut v,
                    x,
                    y,
                    cw,
                    "Webhook",
                    Some(self.status(Area::Webhook)),
                    Some((RHit::On(Area::Webhook), saved.webhook.enabled)),
                    &rows,
                    Some(Dlg::Webhook),
                    dpi,
                    ms,
                ) + gap;
                if let Some(h) = host {
                    let base = format!(
                        "{}://{h}:{}",
                        if saved.webhook.tls { "https" } else { "http" },
                        saved.webhook.port
                    );
                    let rows = [
                        ("JSON".to_string(), format!("{base}/webhook"), Tone::Primary),
                        (
                            "ntfy".to_string(),
                            format!("{base}/<{}>", tr(l, "主題", "topic")),
                            Tone::Primary,
                        ),
                        ("Gotify".to_string(), format!("{base}/message"), Tone::Primary),
                    ];
                    y = self.card(
                        &mut v,
                        x,
                        y,
                        cw,
                        tr(l, "網址", "Addresses"),
                        Some((
                            tr(
                                l,
                                "權杖放在 Authorization: Bearer、X-Gotify-Key 或 ?token=",
                                "Send the token as Authorization: Bearer, X-Gotify-Key or ?token=",
                            )
                            .into(),
                            Tone::Secondary,
                        )),
                        None,
                        &rows,
                        None,
                        dpi,
                        ms,
                    ) + gap;
                } else {
                    y = Self::note(&mut v, x, y, cw, not_managed.into(), Tone::Muted, dpi, ms);
                }
            }
            Area::Ntp => {
                // What the NAS is told about this PC's clock (Windows Time, read every minute).
                let ours = |stratum: u8| stratum.saturating_add(1).min(15);
                let clock = match self.recv.as_ref().and_then(|v| v.ntp_status.clock) {
                    Some(nlm_core::ntp::Clock::Synced { stratum }) => (
                        match l {
                            Lang::En => format!("Synchronized (stratum {})", ours(stratum)),
                            Lang::Ja => format!("同期済み（階層 {}）", ours(stratum)),
                            Lang::Zh => format!("已同步（層級 {}）", ours(stratum)),
                        },
                        Tone::Ok,
                    ),
                    _ => (
                        tr(
                            l,
                            "未同步：Windows 兩天內沒有成功校時（或沒有時間來源），NAS 不會採用這台電腦的時間",
                            "Not synchronized: Windows has not set the time from a source in two days; the NAS will not take this PC's time",
                        )
                        .to_string(),
                        Tone::Caution,
                    ),
                };
                let rows = [
                    (
                        tr(l, "埠（UDP）", "Port (UDP)").to_string(),
                        saved.ntp.port.to_string(),
                        Tone::Primary,
                    ),
                    (tr(l, "這台電腦的時鐘", "This PC's clock").to_string(), clock.0, clock.1),
                ];
                y = self.card(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "時間服務（NTP）", "Time server (NTP)"),
                    Some(self.status(Area::Ntp)),
                    Some((RHit::On(Area::Ntp), saved.ntp.enabled)),
                    &rows,
                    Some(Dlg::Ntp),
                    dpi,
                    ms,
                ) + gap;
                let hint = match (host, l) {
                    (Some(h), Lang::Zh) => format!(
                        "NAS 端：控制台 → 一般設定 → 時間，選「與網際網路時間伺服器同步」，伺服器填 {h}。只回應允許的傳送者；時間來自這台電腦（由 Windows 校時）。"
                    ),
                    (Some(h), Lang::En) => format!(
                        "On the NAS: General Settings → Time, synchronize with an Internet time server, server {h}. Only allowed senders get an answer; the time is this PC's (kept by Windows)."
                    ),
                    (Some(h), Lang::Ja) => format!(
                        "NAS 側：コントロールパネル → 一般設定 → 時刻で「インターネットタイムサーバーと同期」を選び、サーバーに {h} を入力。許可した送信元にだけ応答します。時刻はこの PC のもの（Windows が同期）です。"
                    ),
                    (None, _) => not_managed.into(),
                };
                y = Self::note(&mut v, x, y, cw, hint, Tone::Muted, dpi, ms);
            }
            Area::Retention => {
                let p = self.policy;
                for i in 0..3 {
                    let (title, desc, unit, _) = ret_rule(i, l);
                    let val = p.and_then(|p| ret_get(&p, i));
                    let rows = match val {
                        Some(n) => vec![(
                            tr(l, "設定值", "Value").to_string(),
                            format!("{} {unit}", group(n)),
                            Tone::Primary,
                        )],
                        None => Vec::new(),
                    };
                    let ci = begin_card(&mut v, x, y, cw);
                    let hy = card_header(&mut v, x, y, cw, title, Some((desc.into(), Tone::Secondary)), dpi);
                    v.push(El::Toggle(
                        crate::form::toggle_rect(x + cw, header_mid(y, hy), dpi),
                        RHit::RetOn(i),
                        val.is_some(),
                        self.connected && p.is_some(),
                    ));
                    let mut by = hy;
                    if !rows.is_empty() {
                        by = seam(&mut v, x, hy, cw, dpi);
                        let ry = value_rows(&mut v, x, by, cw, &rows, dpi, ms);
                        let label = tr(l, "編輯", "Edit");
                        v.push(El::Subtle(
                            crate::form::row_end_rect(x + cw, by + s(8) + s(15), label, dpi, ms),
                            RHit::Edit(Dlg::Retention(i)),
                            label.into(),
                            self.connected && self.editing.is_none(),
                        ));
                        by = ry + s(6);
                    }
                    y = end_card(&mut v, ci, by) + gap;
                }
                // Run now / defaults, with the counts.
                let ci = begin_card(&mut v, x, y, cw);
                let st = self.stored;
                let hy = card_header(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "目前的通知", "Stored notifications"),
                    Some((
                        match l {
                            Lang::Zh => format!(
                                "收件匣 {} 則（未讀 {}）、封存 {} 則；每天自動整理一次",
                                st.inbox, st.unread, st.archived
                            ),
                            Lang::En => format!(
                                "Inbox {} ({} unread), archive {}; tidied daily",
                                st.inbox, st.unread, st.archived
                            ),
                            Lang::Ja => format!(
                                "受信トレイ {} 件（未読 {}）、アーカイブ {} 件。毎日自動で整理します",
                                st.inbox, st.unread, st.archived
                            ),
                        },
                        Tone::Secondary,
                    )),
                    dpi,
                );
                let run = tr(l, "立即整理", "Tidy now");
                let def = tr(l, "還原預設值", "Defaults");
                // Row-end flat buttons (Tor ui-design §6.5); "defaults" just left of "tidy".
                let rr = crate::form::row_end_rect(x + cw, header_mid(y, hy), run, dpi, ms);
                v.push(El::Subtle(rr, RHit::RunNow, run.into(), self.connected && p.is_some()));
                let dw = crate::form::flat_w(ms, def, dpi);
                v.push(El::Subtle(
                    Rect::new(rr.x - s(4) - dw, rr.y, dw, rr.h),
                    RHit::RetDefaults,
                    def.into(),
                    self.connected && p.is_some_and(|p| p != RetentionPolicy::default()),
                ));
                y = end_card(&mut v, ci, hy) + gap;
                if let Some(r) = &self.report {
                    let text = match l {
                        Lang::Zh => format!("已整理：封存 {} 則、刪除 {} 則", r.archived, r.deleted),
                        Lang::En => format!("Done: {} archived, {} deleted", r.archived, r.deleted),
                        Lang::Ja => format!("整理しました：アーカイブ {} 件、削除 {} 件", r.archived, r.deleted),
                    };
                    y = Self::note(&mut v, x, y, cw, text, Tone::Ok, dpi, ms);
                }
            }
        }
        // Result of a switch or a dialog that closed.
        let note = if self.busy {
            Some((
                tr(l, "儲存中…（需要系統管理員）", "Saving… (administrator)").to_string(),
                Tone::Caution,
            ))
        } else if let Some(e) = &self.error {
            Some((e.clone(), Tone::Err))
        } else {
            match &self.result {
                Some(Err(e)) if self.editing.is_none() => Some((e.clone(), Tone::Err)),
                _ => None,
            }
        };
        if let Some((t, tone)) = note {
            y = Self::note(&mut v, x, y, cw, t, tone, dpi, ms);
        }
        (v, y + s(24))
    }

    /// TLS certificate card (shared by SMTP and syslog / webhook over TLS).
    fn cert_card(&self, v: &mut Vec<El<RHit, RField>>, x: i32, y: i32, cw: i32, dpi: u32, ms: &dyn Measure) -> i32 {
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let cert = self.recv.as_ref().and_then(|r| r.smtp_status.certificate.clone());
        let ci = begin_card(v, x, y, cw);
        let status = match (&cert, &self.cert_result, self.cert_busy) {
            (_, _, true) => (tr(l, "產生中…", "Making…").to_string(), Tone::Caution),
            (_, Some(Err(e)), _) => (e.clone(), Tone::Err),
            (Some(c), _, _) => {
                let days = c.days_left(now());
                (
                    match l {
                        Lang::Zh => format!("自簽，{}：剩 {days} 天，到期前 30 天自動更新", c.host),
                        Lang::En => format!("Self-signed, {}: {days} days left, renewed 30 days before", c.host),
                        Lang::Ja => format!("自己署名、{}：残り {days} 日、期限の 30 日前に自動更新", c.host),
                    },
                    if days <= 30 { Tone::Caution } else { Tone::Secondary },
                )
            }
            (None, _, _) => (
                tr(l, "使用加密時自動產生", "Made when encryption is used").into(),
                Tone::Secondary,
            ),
        };
        let hy = card_header(v, x, y, cw, tr(l, "TLS 憑證", "TLS certificate"), Some(status), dpi);
        let label = tr(l, "重新產生憑證", "Make a new one");
        v.push(El::Subtle(
            crate::form::row_end_rect(x + cw, header_mid(y, hy) - s(15) + s(15), label, dpi, ms),
            RHit::RenewCert,
            label.into(),
            self.on() && cert.is_some() && !self.cert_busy,
        ));
        let mut by = hy;
        if let Some(c) = &cert {
            by = seam(v, x, hy, cw, dpi);
            by = value_rows(
                v,
                x,
                by,
                cw,
                &[
                    (tr(l, "金鑰", "Key").into(), c.key.clone(), Tone::Primary),
                    ("SHA-256".into(), c.fingerprint.clone(), Tone::Primary),
                ],
                dpi,
                ms,
            ) + s(6);
        }
        end_card(v, ci, by)
    }

    /// The dialog being edited.
    fn dialog(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<RHit, RField>>> {
        let dlg = self.editing?;
        let s = |n| scale(n, dpi);
        let l = self.lang;
        let mut v = Vec::new();
        let title = match dlg {
            Dlg::Senders => tr(l, "允許的傳送者", "Allowed senders"),
            Dlg::Smtp => tr(l, "電子郵件（SMTP）", "E-mail (SMTP)"),
            Dlg::Syslog => "Syslog",
            Dlg::Snmp => "SNMP Trap",
            Dlg::Webhook => "Webhook",
            Dlg::Ntp => tr(l, "時間服務（NTP）", "Time server (NTP)"),
            Dlg::Retention(i) => ret_rule(i, l).0,
        };
        let (dr, y0) = begin_dialog(&mut v, panel, s(720), title, dpi);
        let (x, cw) = (dr.x, dr.w);
        let mut y = y0 - s(14);
        let on = self.on() && !self.busy;
        let row = |v: &mut Vec<El<RHit, RField>>, y: i32, label: &str, hit: RHit, state: bool| {
            let bx = row_label(v, x, y, cw, label, dpi);
            v.push(El::Toggle(Rect::new(bx, y + s(6), s(40), s(20)), hit, state, on));
        };
        let d = &self.draft;
        match dlg {
            Dlg::Senders => {
                row(
                    &mut v,
                    y,
                    tr(l, "允許固定 IP 的裝置", "Allow fixed devices"),
                    RHit::Sw(DSw::Fixed),
                    d.senders.fixed_devices,
                );
                y += s(44);
                field_row(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "其他允許的 IP（逗號分隔）", "Other addresses (commas)"),
                    RField::Extra,
                    "",
                    s(320),
                    dpi,
                );
                y += s(44);
                row(
                    &mut v,
                    y,
                    tr(l, "核對 MAC 位址（防冒用 NAS 的 IP）", "Check MAC (no IP spoofing)"),
                    RHit::Sw(DSw::VerifyMac),
                    d.senders.verify_mac,
                );
                y += s(44);
                row(
                    &mut v,
                    y,
                    tr(l, "允許這台電腦（測試用）", "Allow this PC (tests)"),
                    RHit::Sw(DSw::Local),
                    d.senders.allow_local,
                );
                y += s(44);
            }
            Dlg::Smtp => {
                field_row(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "埠", "Port"),
                    RField::SmtpPort,
                    "25",
                    s(120),
                    dpi,
                );
                y += s(44);
                let bx = row_label(&mut v, x, y, cw, tr(l, "安全連線", "Encryption"), dpi);
                Self::segments(
                    &mut v,
                    bx,
                    y,
                    &[
                        (
                            RHit::Security(SmtpSecurity::None),
                            tr(l, "無", "None"),
                            d.smtp.security == SmtpSecurity::None,
                        ),
                        (
                            RHit::Security(SmtpSecurity::StartTls),
                            "STARTTLS",
                            d.smtp.security == SmtpSecurity::StartTls,
                        ),
                        (
                            RHit::Security(SmtpSecurity::Tls),
                            "SSL/TLS",
                            d.smtp.security == SmtpSecurity::Tls,
                        ),
                    ],
                    on,
                    dpi,
                    ms,
                );
                y += s(44);
                row(
                    &mut v,
                    y,
                    tr(l, "允許舊式加密（如 QTS 4.3）", "Allow old TLS (e.g. QTS 4.3)"),
                    RHit::Sw(DSw::Legacy),
                    d.tls.allow_legacy,
                );
                y += s(44);
                row(
                    &mut v,
                    y,
                    tr(l, "需要帳號密碼", "Login required"),
                    RHit::Sw(DSw::Auth),
                    d.smtp.require_auth,
                );
                y += s(44);
                if d.smtp.require_auth {
                    field_row(
                        &mut v,
                        x,
                        y,
                        cw,
                        tr(l, "帳號", "User"),
                        RField::SmtpUser,
                        "",
                        s(240),
                        dpi,
                    );
                    y += s(44);
                    let set = self.recv.as_ref().is_some_and(|r| r.smtp_status.password_set);
                    let label = if set {
                        tr(l, "密碼（已設定；留空＝不變更）", "Password (set; empty = keep)")
                    } else {
                        tr(l, "密碼", "Password")
                    };
                    field_row(&mut v, x, y, cw, label, RField::SmtpPassword, "", s(240), dpi);
                    y += s(44);
                }
            }
            Dlg::Syslog => {
                field_row(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "埠（UDP 與 TCP）", "Port (UDP and TCP)"),
                    RField::SyslogPort,
                    "514",
                    s(120),
                    dpi,
                );
                y += s(44);
                let bx = row_label(&mut v, x, y, cw, tr(l, "只收這個嚴重度以上", "Minimum severity"), dpi);
                let items: Vec<(RHit, &str, bool)> = LEVELS
                    .iter()
                    .map(|lv| (RHit::Level(*lv), level_label(l, *lv), d.syslog.min_severity == *lv))
                    .collect();
                Self::segments(&mut v, bx, y, &items, on, dpi, ms);
                y += s(44);
                row(
                    &mut v,
                    y,
                    tr(l, "TLS（只用 TCP，RFC 5425）", "TLS (TCP only)"),
                    RHit::Sw(DSw::SyslogTls),
                    d.syslog.tls,
                );
                y += s(44);
            }
            Dlg::Ntp => {
                field_row(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "埠（UDP）", "Port (UDP)"),
                    RField::NtpPort,
                    "123",
                    s(120),
                    dpi,
                );
                y += s(44);
            }
            Dlg::Snmp => {
                field_row(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "埠（UDP）", "Port (UDP)"),
                    RField::SnmpPort,
                    "162",
                    s(120),
                    dpi,
                );
                y += s(44);
                let bx = row_label(&mut v, x, y, cw, tr(l, "版本", "Version"), dpi);
                let v3_mode = !d.snmp.accept_community;
                Self::segments(
                    &mut v,
                    bx,
                    y,
                    &[
                        (RHit::SnmpVersion(false), "v1／v2c", !v3_mode),
                        (RHit::SnmpVersion(true), "v3", v3_mode),
                    ],
                    on,
                    dpi,
                    ms,
                );
                y += s(44);
                if v3_mode {
                    field_row(
                        &mut v,
                        x,
                        y,
                        cw,
                        tr(l, "使用者", "User"),
                        RField::V3User,
                        "",
                        s(240),
                        dpi,
                    );
                    y += s(44);
                    let bx = row_label(&mut v, x, y, cw, tr(l, "驗證", "Authentication"), dpi);
                    Self::segments(
                        &mut v,
                        bx,
                        y,
                        &[
                            (
                                RHit::Auth(AuthProtocol::None),
                                tr(l, "無", "None"),
                                d.snmp.v3.auth == AuthProtocol::None,
                            ),
                            (
                                RHit::Auth(AuthProtocol::Md5),
                                "MD5",
                                d.snmp.v3.auth == AuthProtocol::Md5,
                            ),
                            (
                                RHit::Auth(AuthProtocol::Sha),
                                "SHA",
                                d.snmp.v3.auth == AuthProtocol::Sha,
                            ),
                        ],
                        on,
                        dpi,
                        ms,
                    );
                    y += s(44);
                    let v3 = self.recv.as_ref().and_then(|r| r.snmp_status.v3.clone());
                    if d.snmp.v3.auth != AuthProtocol::None {
                        let set = v3.as_ref().is_some_and(|v| v.auth_set);
                        let label = if set {
                            tr(
                                l,
                                "驗證密碼（已設定；留空＝不變更）",
                                "Auth password (set; empty = keep)",
                            )
                        } else {
                            tr(l, "驗證密碼（8 字元以上）", "Auth password (8+)")
                        };
                        field_row(&mut v, x, y, cw, label, RField::V3AuthPw, "", s(240), dpi);
                        y += s(44);
                        let bx = row_label(&mut v, x, y, cw, tr(l, "加密", "Privacy"), dpi);
                        Self::segments(
                            &mut v,
                            bx,
                            y,
                            &[
                                (
                                    RHit::Priv(PrivProtocol::None),
                                    tr(l, "無", "None"),
                                    d.snmp.v3.privacy == PrivProtocol::None,
                                ),
                                (
                                    RHit::Priv(PrivProtocol::Des),
                                    "DES",
                                    d.snmp.v3.privacy == PrivProtocol::Des,
                                ),
                                (
                                    RHit::Priv(PrivProtocol::Aes),
                                    "AES",
                                    d.snmp.v3.privacy == PrivProtocol::Aes,
                                ),
                            ],
                            on,
                            dpi,
                            ms,
                        );
                        y += s(44);
                        if d.snmp.v3.privacy != PrivProtocol::None {
                            let set = v3.as_ref().is_some_and(|v| v.priv_set);
                            let label = if set {
                                tr(
                                    l,
                                    "加密密碼（已設定；留空＝不變更）",
                                    "Privacy password (set; empty = keep)",
                                )
                            } else {
                                tr(l, "加密密碼（8 字元以上）", "Privacy password (8+)")
                            };
                            field_row(&mut v, x, y, cw, label, RField::V3PrivPw, "", s(240), dpi);
                            y += s(44);
                        }
                        // Probes are never warned about; answering lets a NAS that discovers
                        // this PC first (Informs) deliver.
                        row(
                            &mut v,
                            y,
                            tr(l, "回應 SNMPv3 探索封包", "Answer SNMPv3 discovery"),
                            RHit::Sw(DSw::Discovery),
                            !d.snmp.v3.ignore_discovery,
                        );
                        y += s(44);
                    }
                } else {
                    field_row(&mut v, x, y, cw, "Community", RField::Community, "public", s(240), dpi);
                    y += s(44);
                }
                let bx = row_label(&mut v, x, y, cw, tr(l, "只收這個嚴重度以上", "Minimum severity"), dpi);
                let items: Vec<(RHit, &str, bool)> = LEVELS
                    .iter()
                    .map(|lv| (RHit::Level(*lv), level_label(l, *lv), d.snmp.min_severity == *lv))
                    .collect();
                Self::segments(&mut v, bx, y, &items, on, dpi, ms);
                y += s(44);
            }
            Dlg::Webhook => {
                field_row(
                    &mut v,
                    x,
                    y,
                    cw,
                    tr(l, "埠（TCP）", "Port (TCP)"),
                    RField::WebhookPort,
                    "8088",
                    s(120),
                    dpi,
                );
                y += s(44);
                row(&mut v, y, "HTTPS", RHit::Sw(DSw::WebhookTls), d.webhook.tls);
                y += s(44);
                row(
                    &mut v,
                    y,
                    tr(l, "需要權杖", "Token required"),
                    RHit::Sw(DSw::RequireToken),
                    d.webhook.require_token,
                );
                y += s(44);
                if d.webhook.require_token {
                    let set = self
                        .recv
                        .as_ref()
                        .is_some_and(|r| r.webhook_status.token_set == Some(true));
                    let label = if set {
                        tr(l, "權杖（已設定；留空＝不變更）", "Token (set; empty = keep)")
                    } else {
                        tr(l, "權杖（16 字元以上）", "Token (16+)")
                    };
                    let r = field_row(&mut v, x, y, cw, label, RField::Token, "", s(300), dpi);
                    let g = tr(l, "產生", "Generate");
                    v.push(El::Button(
                        Rect::new(r.right() + s(8), y, bw(ms, g, dpi), s(32)),
                        RHit::Generate,
                        g.into(),
                        false,
                        on,
                    ));
                    y += s(44);
                }
                let bx = row_label(&mut v, x, y, cw, tr(l, "只收這個嚴重度以上", "Minimum severity"), dpi);
                let items: Vec<(RHit, &str, bool)> = LEVELS
                    .iter()
                    .map(|lv| (RHit::Level(*lv), level_label(l, *lv), d.webhook.min_severity == *lv))
                    .collect();
                Self::segments(&mut v, bx, y, &items, on, dpi, ms);
                y += s(44);
            }
            Dlg::Retention(i) => {
                let (_, desc, unit, (lo, hi)) = ret_rule(i, l);
                v.push(El::Text(
                    Rect::new(x + s(m::CARD_PAD), y, cw - 2 * s(m::CARD_PAD), s(20)),
                    desc.into(),
                    Font::Caption,
                    Tone::Secondary,
                ));
                y += s(30);
                let label = match l {
                    Lang::Zh => format!("{unit}（{}–{}）", group(lo), group(hi)),
                    Lang::En => format!("{unit} ({}–{})", group(lo), group(hi)),
                    Lang::Ja => format!("{unit}（{}–{}）", group(lo), group(hi)),
                };
                field_row(&mut v, x, y, cw, &label, RField::Retention(i), "", s(160), dpi);
                y += s(44);
            }
        }
        // Save / Cancel with the problem, if any.
        let pad = s(m::CARD_PAD);
        // Retention needs no administrator; the rest are saved through UAC (shield).
        let admin = !matches!(dlg, Dlg::Retention(_));
        let save = tr(l, "儲存", "Save");
        let cancel = tr(l, "取消", "Cancel");
        // Save (primary) and Cancel, centred under the content (Tor ui-design §6.5).
        let (sr, _) = crate::form::dialog_buttons(
            &mut v,
            x,
            y + s(8),
            cw,
            (RHit::Save, save, admin, on),
            (RHit::Cancel, cancel, !self.busy),
            dpi,
            ms,
        );
        let problem = match dlg {
            Dlg::Retention(i) => self.retention_value(i).err(),
            other => self.compose(other).err(),
        };
        let (text, tone) = if self.busy {
            (tr(l, "儲存中…", "Saving…").to_string(), Tone::Caution)
        } else if let Some(Err(e)) = &self.result {
            (e.clone(), Tone::Err)
        } else if let Some(p) = problem {
            (p, Tone::Err)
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

    fn retention_value(&self, i: usize) -> Result<u32, String> {
        let (_, _, _, (lo, hi)) = ret_rule(i, self.lang);
        match self.form.text(RField::Retention(i)).trim().parse::<u32>() {
            Ok(v) if (lo..=hi).contains(&v) => Ok(v),
            _ => Err(match self.lang {
                Lang::Zh => format!("需為 {}–{}", group(lo), group(hi)),
                Lang::En => format!("{}–{}", group(lo), group(hi)),
                Lang::Ja => format!("{}–{} で指定してください", group(lo), group(hi)),
            }),
        }
    }
}

impl FormPage for ReceiversPage {
    type H = RHit;
    type F = RField;

    fn form(&self) -> &Form<RField> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<RField> {
        &mut self.form
    }

    fn order(&self) -> Vec<RField> {
        use RField::*;
        match self.editing {
            Some(Dlg::Senders) => vec![Extra],
            Some(Dlg::Smtp) => vec![SmtpPort, SmtpUser, SmtpPassword],
            Some(Dlg::Syslog) => vec![SyslogPort],
            Some(Dlg::Snmp) if self.draft.snmp.accept_community => vec![SnmpPort, Community],
            Some(Dlg::Snmp) => vec![SnmpPort, V3User, V3AuthPw, V3PrivPw],
            Some(Dlg::Webhook) => vec![WebhookPort, Token],
            Some(Dlg::Ntp) => vec![NtpPort],
            Some(Dlg::Retention(i)) => vec![Retention(i)],
            None => Vec::new(),
        }
    }

    fn placeholder(&self, f: RField, ph: &'static str) -> &'static str {
        let r = self.recv.as_ref();
        let set = match f {
            RField::SmtpPassword => r.is_some_and(|r| r.smtp_status.password_set),
            RField::Token => r.is_some_and(|r| r.webhook_status.token_set == Some(true)),
            RField::V3AuthPw => r.and_then(|r| r.snmp_status.v3.as_ref()).is_some_and(|v| v.auth_set),
            RField::V3PrivPw => r.and_then(|r| r.snmp_status.v3.as_ref()).is_some_and(|v| v.priv_set),
            _ => false,
        };
        if set {
            tr(self.lang, "（不變更）", "(unchanged)")
        } else {
            ph
        }
    }

    fn modal(&self, panel: Rect, dpi: u32, m: &dyn Measure) -> Option<Vec<El<RHit, RField>>> {
        self.dialog(panel, dpi, m)
    }

    fn click(&mut self, h: RHit) {
        let l = self.lang;
        match h {
            RHit::Edit(d) => {
                if let Some(s) = self.saved() {
                    self.draft = s;
                }
                self.result = None;
                self.error = None;
                self.fill();
                self.editing = Some(d);
            }
            RHit::Cancel => {
                self.editing = None;
                self.result = None;
            }
            RHit::Save => match self.editing {
                Some(Dlg::Retention(i)) => match (self.retention_value(i), self.policy) {
                    (Ok(v), Some(mut p)) => {
                        ret_set(&mut p, i, Some(v));
                        self.remembered[i] = v;
                        self.policy = Some(p);
                        self.commands.push(UiCommand::SetRetention(p));
                        self.editing = None;
                    }
                    (Err(e), _) => self.result = Some(Err(e)),
                    _ => {}
                },
                Some(dlg) => match self.compose(dlg) {
                    Ok(d) => {
                        let secrets = Secrets {
                            smtp: if dlg == Dlg::Smtp {
                                self.typed(RField::SmtpPassword)
                            } else {
                                None
                            },
                            snmp_auth: if dlg == Dlg::Snmp && !d.snmp.accept_community {
                                self.typed(RField::V3AuthPw)
                            } else {
                                None
                            },
                            snmp_priv: if dlg == Dlg::Snmp && !d.snmp.accept_community {
                                self.typed(RField::V3PrivPw)
                            } else {
                                None
                            },
                            webhook_token: if dlg == Dlg::Webhook {
                                self.typed(RField::Token)
                            } else {
                                None
                            },
                            ..Default::default()
                        };
                        self.send(d, secrets);
                    }
                    Err(e) => self.result = Some(Err(e)),
                },
                None => {}
            },
            RHit::On(a) => {
                let Some(mut d) = self.saved() else { return };
                let dlg = match a {
                    Area::Smtp => {
                        d.smtp.enabled = !d.smtp.enabled;
                        Dlg::Smtp
                    }
                    Area::Syslog => {
                        d.syslog.enabled = !d.syslog.enabled;
                        Dlg::Syslog
                    }
                    Area::Snmp => {
                        d.snmp.enabled = !d.snmp.enabled;
                        Dlg::Snmp
                    }
                    Area::Webhook => {
                        d.webhook.enabled = !d.webhook.enabled;
                        Dlg::Webhook
                    }
                    Area::Ntp => {
                        d.ntp.enabled = !d.ntp.enabled;
                        Dlg::Ntp
                    }
                    _ => return,
                };
                let token_missing = a == Area::Webhook
                    && d.webhook.enabled
                    && d.webhook.require_token
                    && !self
                        .recv
                        .as_ref()
                        .is_some_and(|r| r.webhook_status.token_set == Some(true));
                match Self::check(&d, l) {
                    // Something is missing: open the dialog with the switch already on.
                    Err(_) if !token_missing => {
                        self.error = Self::check(&d, l).err();
                    }
                    _ if token_missing => {
                        self.draft = d;
                        self.fill();
                        self.editing = Some(dlg);
                    }
                    _ => {
                        self.error = None;
                        self.send(d, Secrets::default());
                    }
                }
            }
            RHit::Sw(sw) => {
                let d = &mut self.draft;
                match sw {
                    DSw::Fixed => d.senders.fixed_devices = !d.senders.fixed_devices,
                    DSw::Local => d.senders.allow_local = !d.senders.allow_local,
                    DSw::VerifyMac => d.senders.verify_mac = !d.senders.verify_mac,
                    DSw::Legacy => d.tls.allow_legacy = !d.tls.allow_legacy,
                    DSw::Auth => d.smtp.require_auth = !d.smtp.require_auth,
                    DSw::SyslogTls => d.syslog.tls = !d.syslog.tls,
                    DSw::WebhookTls => d.webhook.tls = !d.webhook.tls,
                    DSw::RequireToken => d.webhook.require_token = !d.webhook.require_token,
                    DSw::Discovery => d.snmp.v3.ignore_discovery = !d.snmp.v3.ignore_discovery,
                }
                self.result = None;
            }
            RHit::Security(sec) => {
                // The usual port follows the choice unless a custom one was set.
                let port = self.form.text(RField::SmtpPort);
                if port.trim() == self.draft.smtp.security.usual_port().to_string() {
                    self.form.refresh(RField::SmtpPort, &sec.usual_port().to_string());
                }
                self.form.set_default(RField::SmtpPort, &sec.usual_port().to_string());
                self.draft.smtp.security = sec;
            }
            RHit::Level(lv) => match self.editing {
                Some(Dlg::Syslog) => self.draft.syslog.min_severity = lv,
                Some(Dlg::Snmp) => self.draft.snmp.min_severity = lv,
                Some(Dlg::Webhook) => self.draft.webhook.min_severity = lv,
                _ => {}
            },
            RHit::Auth(a) => {
                self.draft.snmp.v3.auth = a;
                if a == AuthProtocol::None {
                    self.draft.snmp.v3.privacy = PrivProtocol::None;
                }
            }
            RHit::Priv(p) => self.draft.snmp.v3.privacy = p,
            RHit::SnmpVersion(v3) => {
                self.draft.snmp.accept_community = !v3;
                self.form.focus = None;
            }
            RHit::Generate => {
                let token = nlm_core::token::random_token();
                self.form.refresh(RField::Token, &token);
                // Shown so it can be copied into the sender.
                if let Some(t) = self.form.inputs.get_mut(&RField::Token) {
                    t.reveal = true;
                }
            }
            RHit::RenewCert => {
                if !self.cert_busy {
                    self.cert_busy = true;
                    self.cert_result = None;
                    self.commands.push(UiCommand::RenewCertificate);
                }
            }
            RHit::RetOn(i) => {
                let Some(mut p) = self.policy else { return };
                let v = match ret_get(&p, i) {
                    Some(_) => None,
                    None => Some(self.remembered[i]),
                };
                ret_set(&mut p, i, v);
                self.policy = Some(p);
                self.commands.push(UiCommand::SetRetention(p));
            }
            RHit::RetDefaults => {
                let p = RetentionPolicy::default();
                self.policy = Some(p);
                self.commands.push(UiCommand::SetRetention(p));
            }
            RHit::RunNow => {
                self.report = None;
                self.commands.push(UiCommand::ApplyRetention);
            }
        }
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<RHit, RField>>, i32) {
        self.build_area(panel, dpi, ms)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nlm_core::smtp::{SmtpStatus, SyslogStatus};
    use nlm_fluent::frame::{ApproxMeasure, Frame};
    use nlm_fluent::theme::Theme;

    fn view() -> ReceiversView {
        ReceiversView {
            smtp: SmtpConfig::default(),
            syslog: SyslogConfig::default(),
            snmp: SnmpConfig::default(),
            webhook: WebhookConfig::default(),
            senders: SenderAccess::default(),
            tls: TlsSettings::default(),
            reservations: vec![nlm_core::config::Reservation {
                mac: "00:08:9b:00:00:01".into(),
                ip: "192.168.137.92".parse().unwrap(),
                label: "NAS".into(),
            }],
            mode: NetworkMode::ManagedWithNat,
            host: "192.168.137.1".parse().unwrap(),
            smtp_status: SmtpStatus {
                state: SmtpState::Listening,
                listen: Some("192.168.137.1:25".into()),
                ..Default::default()
            },
            syslog_status: SyslogStatus::default(),
            snmp_status: SyslogStatus::default(),
            webhook_status: SyslogStatus::default(),
            ntp: Default::default(),
            ntp_status: SyslogStatus::default(),
        }
    }

    #[test]
    fn cards_dialogs_and_saving() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = ReceiversPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Receivers(Box::new(view())));
        p.apply(UiEvent::Retention(RetentionPolicy::default()));
        for a in [
            Area::Senders,
            Area::Smtp,
            Area::Syslog,
            Area::Snmp,
            Area::Webhook,
            Area::Retention,
        ] {
            p.area = a;
            let (els, h) = p.build(panel, 96, &m);
            assert!(h > 100 && !els.is_empty());
        }
        // SMTP: edit, require a login without a password → refused; with one → applied.
        p.area = Area::Smtp;
        p.click(RHit::Edit(Dlg::Smtp));
        assert!(p.modal(panel, 96, &m).is_some());
        p.click(RHit::Sw(DSw::Auth));
        p.form.refresh(RField::SmtpUser, "nas");
        p.click(RHit::Save);
        assert!(matches!(p.result, Some(Err(_))));
        p.form.refresh(RField::SmtpPassword, "secret");
        p.click(RHit::Security(SmtpSecurity::Tls));
        assert_eq!(p.form.text(RField::SmtpPort), "465");
        p.result = None;
        p.click(RHit::Save);
        match p.commands.last().cloned() {
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
                ConfigChange::Receivers { smtp, secrets, .. } => {
                    assert!(smtp.require_auth && smtp.port == 465 && smtp.username == "nas");
                    assert_eq!(secrets.smtp, Some(Some("secret".into())));
                }
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
        p.apply(UiEvent::NetworkApplied(Origin::Receivers, Ok(vec![])));
        assert!(p.editing.is_none());
        // SNMP: one version at a time; switching shows the other version's boxes.
        p.area = Area::Snmp;
        p.click(RHit::Edit(Dlg::Snmp));
        assert!(p.order().contains(&RField::Community));
        p.click(RHit::SnmpVersion(true));
        assert!(p.order().contains(&RField::V3User) && !p.order().contains(&RField::Community));
        p.click(RHit::Save);
        assert!(matches!(p.result, Some(Err(_))), "v3 needs a user");
        p.result = None;
        p.form.refresh(RField::V3User, "nasuser");
        p.click(RHit::Save);
        match p.commands.last().cloned() {
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
                ConfigChange::Receivers { snmp, .. } => {
                    assert!(!snmp.accept_community && snmp.v3.user == "nasuser");
                }
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
        p.apply(UiEvent::NetworkApplied(Origin::Receivers, Ok(vec![])));
        p.click(RHit::Edit(Dlg::Snmp));
        p.click(RHit::SnmpVersion(false));
        p.form.refresh(RField::Community, "public");
        p.click(RHit::Save);
        match p.commands.last().cloned() {
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
                ConfigChange::Receivers { snmp, .. } => {
                    assert!(snmp.accept_community && snmp.v3.user.is_empty());
                }
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
        p.apply(UiEvent::NetworkApplied(Origin::Receivers, Ok(vec![])));
        // Header switch: saved right away.
        p.click(RHit::On(Area::Syslog));
        assert!(matches!(p.commands.last(), Some(UiCommand::ApplyConfig(..))));
        p.apply(UiEvent::NetworkApplied(Origin::Receivers, Ok(vec![])));
        // Retention: switch and edit.
        p.area = Area::Retention;
        p.click(RHit::RetOn(0));
        assert!(matches!(p.commands.last(), Some(UiCommand::SetRetention(_))));
        p.click(RHit::Edit(Dlg::Retention(2)));
        p.form.refresh(RField::Retention(2), "5");
        p.click(RHit::Save);
        assert!(matches!(p.result, Some(Err(_))));
        p.form.refresh(RField::Retention(2), "5000");
        p.click(RHit::Save);
        assert!(p.editing.is_none());
        let t = Theme::new(true, nlm_fluent::theme::Accent::default());
        let mut f = Frame::default();
        p.page_paint(&mut f, panel, 96, &t, &m, None, None);
    }

    /// The time server: its own card, switch saved right away, port edited in a dialog and
    /// never shared with another UDP receiver.
    #[test]
    fn time_server_card() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = ReceiversPage::new(Lang::Zh);
        p.connected = true;
        let mut v = view();
        v.snmp.enabled = true;
        v.ntp_status = SyslogStatus {
            state: SmtpState::Listening,
            listen: Some("192.168.137.1:123".into()),
            received: 4,
            ..Default::default()
        };
        p.apply(UiEvent::Receivers(Box::new(v)));
        p.area = Area::Ntp;
        let (els, h) = p.build(panel, 96, &m);
        assert!(h > 100 && !els.is_empty());
        assert!(p.status(Area::Ntp).0.contains("192.168.137.1:123"));
        // The PC clock as Windows Time reports it: not known yet / not synchronised is a
        // caution (the NAS will not take the time).
        let clock_row = |els: &[El<RHit, RField>]| {
            els.iter().any(|e| {
                matches!(e, El::Text(_, t, _, Tone::Caution) | El::Para(_, t, _, Tone::Caution) if t.contains("未同步"))
            })
        };
        assert!(clock_row(&els));
        // The long text wraps instead of being cut.
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Para(_, t, _, Tone::Caution) if t.contains("未同步"))));
        let mut v2 = view();
        v2.snmp.enabled = true;
        v2.ntp_status = SyslogStatus {
            state: SmtpState::Listening,
            listen: Some("192.168.137.1:123".into()),
            clock: Some(nlm_core::ntp::Clock::Synced { stratum: 2 }),
            ..Default::default()
        };
        p.apply(UiEvent::Receivers(Box::new(v2)));
        let (els, _) = p.build(panel, 96, &m);
        assert!(!clock_row(&els));
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Text(_, t, ..) if t.contains("已同步（層級 3）"))));
        assert!(p.summaries().iter().any(|(a, _)| *a == Area::Ntp));
        p.click(RHit::On(Area::Ntp));
        match p.commands.last().cloned() {
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
                ConfigChange::Receivers { ntp, .. } => assert!(ntp.enabled && ntp.port == 123),
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
        p.apply(UiEvent::NetworkApplied(Origin::Receivers, Ok(vec![])));
        p.apply(UiEvent::NtpStatus(SyslogStatus::default()));
        p.click(RHit::Edit(Dlg::Ntp));
        assert_eq!(p.order(), vec![RField::NtpPort]);
        assert!(p.modal(panel, 96, &m).is_some());
        p.draft.ntp.enabled = true;
        p.form.refresh(RField::NtpPort, "162");
        p.click(RHit::Save);
        assert!(matches!(p.result, Some(Err(_))), "SNMP has UDP 162");
        p.form.refresh(RField::NtpPort, "1123");
        p.click(RHit::Save);
        match p.commands.last().cloned() {
            Some(UiCommand::ApplyConfig(_, c)) => match *c {
                ConfigChange::Receivers { ntp, .. } => assert_eq!(ntp.port, 1123),
                other => panic!("{other:?}"),
            },
            c => panic!("{c:?}"),
        }
    }

    /// The settings read and a save under way.
    /// Whether `p` is waiting for the answer to a save (for the control center's tests).
    pub(crate) fn is_saving(p: &ReceiversPage) -> bool {
        p.busy
    }

    pub(crate) fn saving() -> ReceiversPage {
        let mut p = ReceiversPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Receivers(Box::new(view())));
        p.apply(UiEvent::Retention(RetentionPolicy::default()));
        p.click(RHit::On(Area::Syslog));
        assert!(p.busy);
        p
    }

    /// S10: another page's answer to its save is not this page's.
    #[test]
    fn another_pages_answer_is_not_this_pages() {
        let mut p = saving();
        for other in Origin::ALL.into_iter().filter(|o| *o != Origin::Receivers) {
            p.apply(UiEvent::NetworkApplied(other, Err("another page".into())));
        }
        assert!(p.busy && p.result.is_none());
        p.apply(UiEvent::NetworkApplied(Origin::Receivers, Err("已取消".into())));
        assert!(!p.busy);
        assert_eq!(p.result, Some(Err("已取消".into())));
    }

    fn texts(p: &ReceiversPage) -> Vec<String> {
        let m = ApproxMeasure { dpi: 96 };
        p.build(Rect::new(195, 0, 945, 700), 96, &m)
            .0
            .into_iter()
            .filter_map(|e| match e {
                El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t),
                _ => None,
            })
            .collect()
    }

    /// I5: every save ends with its own answer, so an error arriving meanwhile is not it,
    /// whichever request failed: the page goes on saving and then shows what its save
    /// answered.
    #[test]
    fn an_error_is_not_the_answer_to_a_save() {
        let mut p = saving();
        p.area = Area::Syslog;
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.busy && p.result.is_none());
        let t = texts(&p);
        assert!(
            t.iter().any(|x| x.starts_with("儲存中…")) && !t.iter().any(|x| x.contains("pipe")),
            "{t:?}"
        );
        p.error = None;
        p.apply(UiEvent::NetworkApplied(Origin::Receivers, Err("已取消".into())));
        assert!(!p.busy);
        assert!(texts(&p).iter().any(|x| x == "已取消"));
    }

    /// A new certificate is answered by its own event, a failure included: an error of
    /// another request does not end the wait, the answer does and its reason is shown.
    #[test]
    fn a_new_certificate_ends_with_its_own_answer() {
        let mut p = ReceiversPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Receivers(Box::new(view())));
        p.apply(UiEvent::Retention(RetentionPolicy::default()));
        p.area = Area::Smtp;
        p.click(RHit::RenewCert);
        assert_eq!(p.commands.last(), Some(&UiCommand::RenewCertificate));
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.cert_busy && p.cert_result.is_none());
        assert!(texts(&p).iter().any(|x| x == "產生中…"));
        p.apply(UiEvent::CertificateRenewed(Err("已取消".into())));
        assert!(!p.cert_busy);
        assert!(texts(&p).iter().any(|x| x == "已取消"));
    }

    /// Reads and retention requests have no answer but an error when they fail: the page
    /// shows those, and no error of a request it did not send.
    #[test]
    fn only_its_own_errors_are_shown() {
        let mut p = ReceiversPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Receivers(Box::new(view())));
        p.apply(UiEvent::Retention(RetentionPolicy::default()));
        p.area = Area::Syslog;
        for kind in Asked::ALL {
            let own = matches!(kind, Asked::Receivers | Asked::Retention);
            p.error = None;
            p.apply(UiEvent::Error(kind, "pipe".into()));
            assert_eq!(p.error.is_some(), own, "{kind:?}");
            assert_eq!(texts(&p).iter().any(|x| x == "pipe"), own, "{kind:?}");
        }
    }
}
