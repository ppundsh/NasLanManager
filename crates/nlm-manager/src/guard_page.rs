//! Settings → 網路防護: every protection of every protocol in one place, sorted into what is
//! always on, what is recommended (on by default, no side effect), what has a side effect,
//! and what needs settings elsewhere (a button opens that area). Switches save at once
//! (UAC); the limits are edited in a dialog. The top card shows what the protection found.

use crate::bridge::{Asked, ConfigChange, Origin, UiCommand, UiEvent};
use crate::form::{
    begin_card, begin_dialog, card_header, end_card, end_dialog, field_row, para_lines, read_error_row, seam, El, Form,
    FormPage, Reading, Tone,
};
use crate::settings_home::SetSub;
use crate::text::{tr, Lang};
use nlm_core::config::{AppConfig, SmtpSecurity};
use nlm_core::guard::{Finding, GuardConfig, GuardStatus};
use nlm_fluent::frame::{Font, Measure};
use nlm_fluent::metrics::{self as m, scale};
use nlm_fluent::textinput as ti;
use nlm_fluent::Rect;

/// A switch on this page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    RogueDhcp,
    ArpWatch,
    UnknownDevice,
    ArpPin,
    StrictMac,
    TrustFsd,
}

/// Where a "go to settings" button leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Sub(SetSub),
    /// The direct-link page.
    Network,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardHit {
    /// Read the settings again (after a failed read).
    Reload,
    Toggle(Item),
    EditLimits(Limits),
    Save,
    Cancel,
    Go(Target),
    Refresh,
}

/// Which numbers the limits dialog edits: the row that opened it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limits {
    /// DHCP packets per second (in all, per MAC) and new MACs per minute.
    Dhcp,
    /// Connections per minute per address.
    Connections,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GField {
    DhcpRate,
    DhcpPerMac,
    NewMacs,
    Connections,
}

/// How a protection behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Always,
    Recommended,
    SideEffect,
    NeedsSetup,
}

enum Control {
    /// Always on: nothing to change.
    Fixed,
    Toggle(Item, bool),
    /// Values set in the limits dialog (one line each), and which part of it.
    Limits(Vec<String>, Limits),
    /// Set in another area: its state, whether that is the best setting (otherwise the state
    /// shows in yellow), and a button.
    Go(Target, String, bool),
}

struct Row {
    name: String,
    desc: String,
    kind: Kind,
    control: Control,
}

struct Section {
    title: String,
    rows: Vec<Row>,
}

pub struct GuardPage {
    lang: Lang,
    form: Form<GField>,
    /// The settings and status shown; `None` until loaded (the page then shows "loading";
    /// "find a setting" lays it out with the defaults meanwhile).
    pub(crate) data: Option<(AppConfig, GuardStatus)>,
    /// The limits dialog, while open.
    editing: Option<Limits>,
    busy: bool,
    /// Reading the settings: what saves them waits for it.
    reading: Reading,
    result: Option<Result<(), String>>,
    pub connected: bool,
    pub cmds: Vec<UiCommand>,
    /// A "go to settings" button was clicked: the control center opens it.
    pub goto: Option<Target>,
    /// Local time offset (seconds) for the findings.
    pub utc_offset: i64,
}

fn on_off(l: Lang, on: bool) -> String {
    if on {
        tr(l, "開啟", "On")
    } else {
        tr(l, "關閉", "Off")
    }
    .into()
}

impl GuardPage {
    pub fn new(lang: Lang) -> Self {
        Self {
            lang,
            form: Form::default(),
            data: None,
            editing: None,
            busy: false,
            reading: Reading::default(),
            result: None,
            connected: false,
            cmds: Vec::new(),
            goto: None,
            utc_offset: 0,
        }
    }

    pub fn load(&mut self) {
        self.reading.ask();
        self.cmds.push(UiCommand::LoadGuard);
    }

    pub fn apply(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Guard(d) => {
                self.data = Some(*d);
                self.reading.done(self.form.now());
            }
            UiEvent::NetworkApplied(o, r) if o == Origin::Guard && self.busy => {
                self.busy = false;
                match r {
                    Ok(_) => {
                        self.editing = None;
                        self.result = Some(Ok(()));
                        self.load();
                    }
                    Err(e) => self.result = Some(Err(e)),
                }
            }
            // Only what this page shows ends with an error: reading its settings. A save and
            // the rest have an answer of their own on every path (this never ends them).
            UiEvent::Error(Asked::Guard, e) => self.reading.fail(&e, self.form.now()),
            _ => {}
        }
    }

    /// The message of a failed read, if any; returns the y below.
    fn load_error_row(
        &self,
        v: &mut Vec<El<GuardHit, GField>>,
        at: (i32, i32, i32),
        dpi: u32,
        ms: &dyn Measure,
    ) -> i32 {
        let state = (&self.reading, self.connected);
        read_error_row(v, at, state, GuardHit::Reload, self.lang, self.form.now(), dpi, ms)
    }

    fn save(&mut self, g: GuardConfig, trust_fsd: bool) {
        if self.busy {
            return;
        }
        if let Some(e) = g.issue() {
            self.result = Some(Err(e.into()));
            return;
        }
        self.busy = true;
        self.result = None;
        self.cmds.push(UiCommand::ApplyConfig(
            Origin::Guard,
            Box::new(ConfigChange::Guard { guard: g, trust_fsd }),
        ));
    }

    fn fill(&mut self) {
        let Some((c, _)) = &self.data else { return };
        let g = c.guard;
        let f = &mut self.form;
        f.set(GField::DhcpRate, &g.dhcp_rate.to_string(), 5, ti::digit_char, false);
        f.set(
            GField::DhcpPerMac,
            &g.dhcp_rate_per_mac.to_string(),
            5,
            ti::digit_char,
            false,
        );
        f.set(
            GField::NewMacs,
            &g.dhcp_new_macs_per_minute.to_string(),
            5,
            ti::digit_char,
            false,
        );
        f.set(
            GField::Connections,
            &g.connections_per_minute.to_string(),
            6,
            ti::digit_char,
            false,
        );
        let d = GuardConfig::default();
        f.set_default(GField::DhcpRate, &d.dhcp_rate.to_string());
        f.set_default(GField::DhcpPerMac, &d.dhcp_rate_per_mac.to_string());
        f.set_default(GField::NewMacs, &d.dhcp_new_macs_per_minute.to_string());
        f.set_default(GField::Connections, &d.connections_per_minute.to_string());
    }

    fn sections(&self, c: &AppConfig, st: &GuardStatus) -> Vec<Section> {
        let l = self.lang;
        let g = c.guard;
        let row = |name: &str, desc: &str, kind, control| Row {
            name: name.into(),
            desc: desc.into(),
            kind,
            control,
        };
        let pinned = if g.arp_pin {
            match &st.pin_error {
                Some(e) => format!("{}{e}", tr(l, "無法綁定：", "Cannot pin: ")),
                None => match l {
                    Lang::Zh => format!("已綁定 {} 個位址", st.pinned.len()),
                    Lang::En => format!("{} address(es) pinned", st.pinned.len()),
                    Lang::Ja => format!("{} 個のアドレスを固定済み", st.pinned.len()),
                },
            }
        } else {
            String::new()
        };
        let mut arp_pin_desc = tr(
            l,
            "這台電腦對固定裝置只認設定的 MAC，不接受偽造的 ARP 回應。副作用：更換 NAS 網卡前要先更新 MAC。",
            "This PC keeps the configured MAC for fixed devices and ignores forged ARP replies. Side effect: update the MAC before replacing the NAS network card.",
        )
        .to_string();
        if !pinned.is_empty() {
            arp_pin_desc = format!("{pinned}。{arp_pin_desc}");
        }
        let limits = match l {
            Lang::Zh => format!("全部 {}／秒、每個 MAC {}／秒", g.dhcp_rate, g.dhcp_rate_per_mac),
            Lang::En => format!("{}/s in all, {}/s per MAC", g.dhcp_rate, g.dhcp_rate_per_mac),
            Lang::Ja => format!("全体 {}／秒、MAC ごと {}／秒", g.dhcp_rate, g.dhcp_rate_per_mac),
        };
        let starve = match l {
            Lang::Zh => format!("每分鐘最多 {} 個新 MAC", g.dhcp_new_macs_per_minute),
            Lang::En => format!("{} new MACs per minute at most", g.dhcp_new_macs_per_minute),
            Lang::Ja => format!("新しい MAC は毎分 {} 個まで", g.dhcp_new_macs_per_minute),
        };
        let conns = match l {
            Lang::Zh => format!("每個位址每分鐘 {} 次", g.connections_per_minute),
            Lang::En => format!("{} per minute per address", g.connections_per_minute),
            Lang::Ja => format!("アドレスごとに毎分 {} 回", g.connections_per_minute),
        };
        let sec = |s: SmtpSecurity| match s {
            SmtpSecurity::None => tr(l, "無（未加密）", "None (plain)"),
            SmtpSecurity::StartTls => "STARTTLS",
            SmtpSecurity::Tls => "SSL/TLS",
        };
        vec![
            Section {
                title: tr(l, "DHCP（直連網路）", "DHCP (direct link)").into(),
                rows: vec![
                    row(
                        tr(l, "只在直連網卡提供 DHCP", "DHCP on the direct link only"),
                        tr(
                            l,
                            "綁定直連網卡；其他網卡的 UDP 67 由防火牆封鎖。格式錯誤的封包不影響服務。",
                            "Bound to the direct link; UDP 67 is blocked on other adapters. Malformed packets cannot stop it.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "只配發給已登記的裝置", "Registered devices only"),
                        tr(
                            l,
                            "未登記的 MAC 拿不到位址，也就無法耗盡位址池。",
                            "Unregistered MACs get no address, so they cannot drain the pool.",
                        ),
                        Kind::NeedsSetup,
                        Control::Go(Target::Network, on_off(l, c.network.dhcp.whitelist_only), c.network.dhcp.whitelist_only),
                    ),
                    row(
                        tr(l, "偵測偽造的 DHCP 伺服器（DHCP Spoofing）", "Detect rogue DHCP servers (spoofing)"),
                        tr(
                            l,
                            "用戶端向其他伺服器索取位址時通知。只能偵測，無法丟棄其他伺服器的封包。",
                            "Reports clients asking another server. Detection only: other servers' packets cannot be dropped.",
                        ),
                        Kind::Recommended,
                        Control::Toggle(Item::RogueDhcp, g.rogue_dhcp_alert),
                    ),
                    row(
                        tr(l, "DHCP 速率限制與耗竭防護（Starvation）", "DHCP rate limit and starvation guard"),
                        tr(
                            l,
                            "超過速率的封包直接丟棄，避免大量請求拖慢服務；限制新出現的 MAC 數量，只配發給已登記的裝置時本來就不會被耗盡。",
                            "Packets over the rate are dropped, so a flood cannot slow the service; new MAC addresses are limited (with registered devices only, the pool cannot be drained anyway).",
                        ),
                        Kind::Recommended,
                        Control::Limits(vec![limits, starve], Limits::Dhcp),
                    ),
                ],
            },
            Section {
                title: tr(l, "ARP（動態 ARP 檢查）", "ARP (dynamic ARP inspection)").into(),
                rows: vec![
                    row(
                        tr(l, "監看直連網路的 ARP", "Watch ARP on the direct link"),
                        tr(
                            l,
                            "固定裝置的位址出現其他 MAC、同一 MAC 使用多個位址時通知。只能偵測。",
                            "Reports a fixed device's address with another MAC, or one MAC on several addresses. Detection only.",
                        ),
                        Kind::Recommended,
                        Control::Toggle(Item::ArpWatch, g.arp_watch),
                    ),
                    row(
                        tr(l, "未登記裝置告警", "Unknown device alert"),
                        tr(
                            l,
                            "直連網路上出現不在 DHCP 設定中的裝置時通知。",
                            "Reports devices on the direct link that are not in the DHCP settings.",
                        ),
                        Kind::Recommended,
                        Control::Toggle(Item::UnknownDevice, g.unknown_device_alert),
                    ),
                    row(
                        tr(l, "ARP 綁定（靜態鄰居項目）", "ARP pinning (static neighbor entries)"),
                        &arp_pin_desc,
                        Kind::SideEffect,
                        Control::Toggle(Item::ArpPin, g.arp_pin),
                    ),
                ],
            },
            Section {
                title: tr(l, "IP Source Guard（接收來源驗證）", "IP source guard (receivers)").into(),
                rows: vec![
                    row(
                        tr(l, "只接受允許的傳送者", "Allowed senders only"),
                        tr(
                            l,
                            "SMTP、Syslog、SNMP、Webhook 只接受允許清單中的位址；其他網卡封鎖接收埠。",
                            "SMTP, syslog, SNMP and webhook accept listed addresses only; their ports are blocked on other adapters.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "核對 MAC 位址", "Check MAC addresses"),
                        tr(
                            l,
                            "固定裝置的位址必須對應設定的 MAC，防止冒用 NAS 的 IP。",
                            "A fixed device's address must match its configured MAC, so nobody can pose as the NAS.",
                        ),
                        Kind::NeedsSetup,
                        Control::Go(Target::Sub(SetSub::Senders), on_off(l, c.senders.verify_mac), c.senders.verify_mac),
                    ),
                    row(
                        tr(l, "嚴格核對 MAC", "Strict MAC checks"),
                        tr(
                            l,
                            "查不到 MAC 時先以 ARP 詢問，仍查不到就拒絕。副作用：NAS 未回應 ARP 時第一則訊息可能遺失。",
                            "Without a known MAC, ask with ARP and refuse if there is no answer. Side effect: a first message can be lost.",
                        ),
                        Kind::SideEffect,
                        Control::Toggle(Item::StrictMac, g.strict_mac),
                    ),
                ],
            },
            Section {
                title: tr(l, "速率限制", "Rate limits").into(),
                rows: vec![
                    row(
                        tr(l, "通知數量上限", "Notification limits"),
                        tr(
                            l,
                            "各接收器每分鐘有通知上限；拒絕連線的通知每小時最多 20 則。",
                            "Every receiver has a per-minute limit; refusal notices are at most 20 per hour.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "連線速率限制", "Connection rate limit"),
                        tr(
                            l,
                            "同一位址連線過於頻繁時拒絕（SMTP、Syslog TCP、Webhook）。",
                            "Too many connections from one address are refused (SMTP, syslog TCP, webhook).",
                        ),
                        Kind::Recommended,
                        Control::Limits(vec![conns], Limits::Connections),
                    ),
                ],
            },
            Section {
                title: tr(l, "電子郵件（SMTP）", "E-mail (SMTP)").into(),
                rows: vec![
                    row(
                        tr(l, "協定層防護", "Protocol protection"),
                        tr(
                            l,
                            "拒絕 SMTP 走私與 STARTTLS 指令注入；長度、大小與逾時上限；登入失敗 5 次封鎖 15 分鐘。",
                            "Refuses SMTP smuggling and STARTTLS injection; length, size and time limits; 5 failed logins lock out for 15 min.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "需要帳號密碼", "Login required"),
                        tr(l, "NAS 需提供帳號密碼才能寄信。", "The NAS must log in to send."),
                        Kind::NeedsSetup,
                        Control::Go(Target::Sub(SetSub::Smtp), on_off(l, c.smtp.require_auth), c.smtp.require_auth),
                    ),
                    row(
                        tr(l, "加密連線", "Encryption"),
                        tr(l, "STARTTLS 或 SSL/TLS；NAS 端要設成一樣。", "STARTTLS or SSL/TLS; the NAS must match."),
                        Kind::NeedsSetup,
                        Control::Go(
                            Target::Sub(SetSub::Smtp),
                            sec(c.smtp.security).into(),
                            c.smtp.security != SmtpSecurity::None,
                        ),
                    ),
                    row(
                        tr(l, "允許舊式加密", "Allow old TLS"),
                        tr(
                            l,
                            "沒有前向保密，只在 NAS 只支援舊式加密（如 QTS 4.3）時開啟。",
                            "No forward secrecy: only for a NAS that offers nothing newer (e.g. QTS 4.3).",
                        ),
                        Kind::SideEffect,
                        Control::Go(Target::Sub(SetSub::Smtp), on_off(l, c.tls.allow_legacy), !c.tls.allow_legacy),
                    ),
                ],
            },
            Section {
                title: "Syslog / SNMP / Webhook".into(),
                rows: vec![
                    row(
                        tr(l, "協定層防護", "Protocol protection"),
                        tr(
                            l,
                            "訊框長度與逾時上限；SNMPv3 重送與時間窗檢查；拒絕 HTTP 走私。",
                            "Frame length and time limits; SNMPv3 replay and time-window checks; refuses HTTP smuggling.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "Syslog 只用 TLS", "Syslog over TLS only"),
                        tr(l, "副作用：UDP 關閉，NAS 要改用 TCP＋TLS。", "Side effect: UDP closes; the NAS must use TCP with TLS."),
                        Kind::NeedsSetup,
                        Control::Go(Target::Sub(SetSub::Syslog), on_off(l, c.syslog.tls), c.syslog.tls),
                    ),
                    row(
                        tr(l, "SNMPv3（驗證與加密）", "SNMPv3 (authenticated, encrypted)"),
                        tr(l, "取代明文的 community。", "Replaces the plain-text community."),
                        Kind::NeedsSetup,
                        Control::Go(
                            Target::Sub(SetSub::Snmp),
                            if !c.snmp.accept_community && c.snmp.v3.enabled() {
                                "v3".into()
                            } else {
                                "v1／v2c".into()
                            },
                            !c.snmp.accept_community && c.snmp.v3.enabled(),
                        ),
                    ),
                    row(
                        tr(l, "Webhook 需要權杖", "Webhook token"),
                        tr(l, "沒有權杖的請求會被拒絕。", "Requests without the token are refused."),
                        Kind::NeedsSetup,
                        Control::Go(
                            Target::Sub(SetSub::Webhook),
                            on_off(l, c.webhook.require_token),
                            c.webhook.require_token,
                        ),
                    ),
                ],
            },
            Section {
                title: tr(l, "時間服務（NTP）", "Time server (NTP)").into(),
                rows: vec![
                    row(
                        tr(l, "時間服務", "Time server"),
                        tr(l, "只在直連網卡回應；以下防護一律啟用。", "Answers on the direct link only; the protections below are always on."),
                        Kind::Always,
                        Control::Go(Target::Sub(SetSub::Ntp), on_off(l, c.ntp.enabled), c.ntp.enabled),
                    ),
                    row(
                        tr(l, "防止放大攻擊", "No amplification"),
                        tr(
                            l,
                            "只回應一般用戶端的時間查詢；管理查詢（mode 6／7，例如 monlist）一律不回應；回應不比請求大。",
                            "Answers plain client time requests only; control queries (mode 6/7, such as monlist) get nothing; an answer is never larger than the request.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "只接受允許的傳送者", "Allowed senders only"),
                        tr(l, "與其他接收器共用同一份清單，預設只有 NAS。", "The same list as the other receivers; by default only the NAS."),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "每個來源的速率限制", "Rate limit per sender"),
                        tr(l, "每個來源每分鐘最多回應 60 次，超過的直接丟棄。", "At most 60 answers a minute per sender; the rest are dropped."),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "防火牆只開直連網卡", "Firewall on the direct link only"),
                        tr(l, "UDP 123 只在直連網卡開放，其他網卡封鎖。", "UDP 123 is open on the direct link only and blocked on other adapters."),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(l, "時鐘未同步時告知 NAS", "Tell the NAS when the clock is not synchronized"),
                        tr(
                            l,
                            "這台電腦兩天內沒有成功校時，回應會標示未同步，NAS 不會採用。",
                            "If this PC has not synchronized in two days, answers say so and the NAS does not take the time.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                ],
            },
            Section {
                title: tr(l, "UPS 與 NAS", "UPS and NAS").into(),
                rows: vec![
                    row(
                        tr(l, "裝置帳密保護", "Device credentials"),
                        tr(
                            l,
                            "帳密只送往設定的位址，位址變更就要重新輸入；斷電類 UPS 指令每次都要系統管理員確認。",
                            "Credentials go only to the configured address and must be entered again when it changes; power commands always need administrator approval.",
                        ),
                        Kind::Always,
                        Control::Fixed,
                    ),
                    row(
                        tr(
                            l,
                            "NAS 的強制關機（FSD）只在電池供電時接受",
                            "The NAS's forced shutdown (FSD) only on battery",
                        ),
                        tr(
                            l,
                            "開啟後只在電池供電時才接受，遭劫持的 NAS 無法單獨讓這台電腦關機；副作用：開啟時，市電下 NAS 要求的關機會被忽略。",
                            "On: obeyed only on battery, so a hijacked NAS cannot shut this PC down alone; side effect: while on, shutdowns ordered on line power are ignored.",
                        ),
                        Kind::SideEffect,
                        // The switch shows "only on battery" = not trusting FSD on line power.
                        Control::Toggle(Item::TrustFsd, !c.ups.shutdown.trust_fsd),
                    ),
                    row(
                        tr(l, "驗證 NAS 的 HTTPS 憑證", "Check the NAS's HTTPS certificate"),
                        tr(l, "防止直連網路上的中間人讀到 NAS 帳密。", "Keeps a man in the middle from reading the NAS account."),
                        Kind::NeedsSetup,
                        Control::Go(Target::Sub(SetSub::Nas), on_off(l, c.nas.verify_tls), c.nas.verify_tls),
                    ),
                ],
            },
            Section {
                title: tr(l, "這台電腦", "This PC").into(),
                rows: vec![row(
                    tr(l, "本機權限與防冒充", "Local permissions"),
                    tr(
                        l,
                        "設定變更需要系統管理員；控制中心確認對方是本服務；資料夾只有系統與管理員可存取。",
                        "Changes need an administrator; the control center checks it talks to this service; the data folder is for SYSTEM and administrators only.",
                    ),
                    Kind::Always,
                    Control::Fixed,
                )],
            },
        ]
    }

    fn finding_text(&self, f: &Finding) -> (String, Tone) {
        let tone = if f.serious() { Tone::Err } else { Tone::Caution };
        (f.describe().0, tone)
    }
}

impl FormPage for GuardPage {
    type H = GuardHit;
    type F = GField;

    fn form(&self) -> &Form<GField> {
        &self.form
    }

    fn form_mut(&mut self) -> &mut Form<GField> {
        &mut self.form
    }

    fn order(&self) -> Vec<GField> {
        match self.editing {
            Some(Limits::Dhcp) => vec![GField::DhcpRate, GField::DhcpPerMac, GField::NewMacs],
            Some(Limits::Connections) => vec![GField::Connections],
            None => Vec::new(),
        }
    }

    fn modal(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> Option<Vec<El<GuardHit, GField>>> {
        let which = self.editing?;
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let mut v = Vec::new();
        let (dlg, mut y) = begin_dialog(
            &mut v,
            panel,
            s(640),
            match which {
                Limits::Dhcp => tr(l, "DHCP 速率限制與耗竭防護", "DHCP rate limit and starvation guard"),
                Limits::Connections => tr(l, "連線速率限制", "Connection rate limit"),
            },
            dpi,
        );
        let (x, cw) = (dlg.x, dlg.w);
        let rows = [
            (
                GField::DhcpRate,
                tr(
                    l,
                    "DHCP 封包／秒（全部，0＝不限）",
                    "DHCP packets/s in all (0 = no limit)",
                ),
            ),
            (
                GField::DhcpPerMac,
                tr(l, "DHCP 封包／秒（每個 MAC）", "DHCP packets/s per MAC"),
            ),
            (
                GField::NewMacs,
                tr(l, "新 MAC／分鐘（耗竭防護）", "New MACs per minute (starvation)"),
            ),
            (
                GField::Connections,
                tr(l, "連線／分鐘（每個位址）", "Connections per minute per address"),
            ),
        ];
        let shown = self.order();
        for (f, label) in rows.into_iter().filter(|(f, _)| shown.contains(f)) {
            field_row(&mut v, x, y, cw, label, f, "", s(120), dpi);
            y += s(44);
        }
        let pad = s(m::CARD_PAD);
        if let Some(Err(e)) = &self.result {
            v.push(El::Text(
                Rect::new(x + pad, y, cw - 2 * pad, s(20)),
                e.clone(),
                Font::Caption,
                Tone::Err,
            ));
            y += s(28);
        }
        // Save (primary, shield) and Cancel, centred under the content (Tor ui-design §6.5).
        crate::form::dialog_buttons(
            &mut v,
            x,
            y + s(8),
            cw,
            (
                GuardHit::Save,
                tr(l, "儲存", "Save"),
                true,
                self.connected && !self.busy && self.reading.error().is_none(),
            ),
            (GuardHit::Cancel, tr(l, "取消", "Cancel"), !self.busy),
            dpi,
            ms,
        );
        let bottom = self.load_error_row(&mut v, (x + pad, y + s(8) + s(32), cw - 2 * pad), dpi, ms) + s(16);
        end_dialog(&mut v, panel, bottom, dpi);
        Some(v)
    }

    fn click(&mut self, h: GuardHit) {
        if h == GuardHit::Reload {
            if self.reading.can_retry() {
                self.load();
            }
            return;
        }
        // What saves the settings starts only from settings that are up to date.
        if matches!(h, GuardHit::Toggle(_) | GuardHit::EditLimits(_) | GuardHit::Save) && !self.reading.settled() {
            return;
        }
        let Some((c, _)) = self.data.clone() else { return };
        match h {
            GuardHit::Toggle(item) => {
                let mut g = c.guard;
                let mut fsd = c.ups.shutdown.trust_fsd;
                match item {
                    Item::RogueDhcp => g.rogue_dhcp_alert = !g.rogue_dhcp_alert,
                    Item::ArpWatch => g.arp_watch = !g.arp_watch,
                    Item::UnknownDevice => g.unknown_device_alert = !g.unknown_device_alert,
                    Item::ArpPin => g.arp_pin = !g.arp_pin,
                    Item::StrictMac => g.strict_mac = !g.strict_mac,
                    Item::TrustFsd => fsd = !fsd,
                }
                self.save(g, fsd);
            }
            GuardHit::EditLimits(which) => {
                self.result = None;
                self.fill();
                self.editing = Some(which);
            }
            GuardHit::Cancel => {
                self.editing = None;
                self.result = None;
            }
            GuardHit::Save => {
                let n = |f: GField| self.form.text(f).trim().parse::<u32>().ok();
                let (Some(a), Some(b), Some(nm), Some(cn)) = (
                    n(GField::DhcpRate),
                    n(GField::DhcpPerMac),
                    n(GField::NewMacs),
                    n(GField::Connections),
                ) else {
                    self.result = Some(Err(tr(self.lang, "需為數字", " must be a number").trim().into()));
                    return;
                };
                let g = GuardConfig {
                    dhcp_rate: a,
                    dhcp_rate_per_mac: b,
                    dhcp_new_macs_per_minute: nm,
                    connections_per_minute: cn,
                    ..c.guard
                };
                self.save(g, c.ups.shutdown.trust_fsd);
            }
            GuardHit::Go(t) => self.goto = Some(t),
            GuardHit::Refresh => self.load(),
            GuardHit::Reload => {} // Above: it works without data.
        }
    }

    fn build(&self, panel: Rect, dpi: u32, ms: &dyn Measure) -> (Vec<El<GuardHit, GField>>, i32) {
        let s = |v| scale(v, dpi);
        let l = self.lang;
        let x = panel.x + s(m::CONTENT_LEFT_PAD);
        let cw = (panel.right() - x - s(m::CONTENT_LEFT_PAD)).max(s(300));
        let pad = s(m::CARD_PAD);
        let gap = s(m::CARD_GAP);
        let mut v = Vec::new();
        let mut y = s(m::FIRST_CARD_Y);
        let failed = self.reading.error().is_some();
        y = self.load_error_row(&mut v, (x, y, cw), dpi, ms);
        y += self.reading.notice.part(gap, self.form.now());
        let Some((c, st)) = &self.data else {
            if failed {
                return (v, y + s(24));
            }
            v.push(El::Text(
                Rect::new(x, y, cw, s(20)),
                if self.connected {
                    tr(l, "載入中…", "Loading…")
                } else {
                    tr(l, "未連線到服務", "Not connected to the service")
                }
                .into(),
                Font::Caption,
                Tone::Muted,
            ));
            return (v, y + s(40));
        };
        // ---- status
        let ci = begin_card(&mut v, x, y, cw);
        let summary = match l {
            Lang::Zh => format!(
                "已丟棄 DHCP 封包 {} 個、拒絕連線 {} 次、最近發現 {} 項",
                st.dhcp_dropped,
                st.connections_refused,
                st.recent.len()
            ),
            Lang::En => format!(
                "{} DHCP packets dropped, {} connections refused, {} recent findings",
                st.dhcp_dropped,
                st.connections_refused,
                st.recent.len()
            ),
            Lang::Ja => format!(
                "破棄した DHCP パケット {}、拒否した接続 {}、最近の検出 {} 件",
                st.dhcp_dropped,
                st.connections_refused,
                st.recent.len()
            ),
        };
        let hy = card_header(
            &mut v,
            x,
            y,
            cw,
            tr(l, "防護狀態", "Protection status"),
            Some((summary, Tone::Secondary)),
            dpi,
        );
        let label = tr(l, "重新整理", "Refresh");
        v.push(El::Subtle(
            crate::form::row_end_rect(x + cw, y + s(18) + s(15), label, dpi, ms),
            GuardHit::Refresh,
            label.into(),
            self.connected,
        ));
        let mut by = hy;
        if !st.recent.is_empty() {
            by = seam(&mut v, x, hy, cw, dpi) + s(8);
            for (t, f) in st.recent.iter().rev().take(5) {
                let (text, tone) = self.finding_text(f);
                v.push(El::Text(
                    Rect::new(x + pad, by, s(150), s(20)),
                    crate::inbox::full_time(*t, self.utc_offset),
                    Font::Caption,
                    Tone::Muted,
                ));
                v.push(El::Text(
                    Rect::new(x + pad + s(150), by, cw - 2 * pad - s(150), s(20)),
                    text,
                    Font::Caption,
                    tone,
                ));
                by += s(24);
            }
            by += s(6);
        }
        y = end_card(&mut v, ci, by) + gap;
        if let Some(r) = &self.result {
            if self.editing.is_none() {
                let (t, tone) = match r {
                    Ok(()) => (tr(l, "已套用", "Applied").to_string(), Tone::Ok),
                    Err(e) => (e.clone(), Tone::Err),
                };
                v.push(El::Text(Rect::new(x, y, cw, s(20)), t, Font::Caption, tone));
                y += s(28);
            }
        }
        // ---- one card per protocol
        let busy_or_off = !self.connected || self.busy || failed;
        for sec in self.sections(c, st) {
            let ci = begin_card(&mut v, x, y, cw);
            let hy = card_header(&mut v, x, y, cw, &sec.title, None, dpi);
            let mut ry = seam(&mut v, x, hy, cw, dpi);
            let n = sec.rows.len();
            for (i, r) in sec.rows.into_iter().enumerate() {
                let (kind_text, kind_tone) = match r.kind {
                    Kind::Always => (tr(l, "一律啟用", "Always on"), Tone::Ok),
                    Kind::Recommended => (tr(l, "建議開啟", "Recommended"), Tone::Accent),
                    Kind::SideEffect => (tr(l, "有副作用", "Side effect"), Tone::Caution),
                    // Settings in another area: no tag.
                    Kind::NeedsSetup => ("", Tone::Secondary),
                };
                let control_w = s(290);
                let tw = cw - 2 * pad - control_w - s(12);
                let name_w = ms.text_width(&r.name, Font::Body) + s(10);
                let name_r = Rect::new(x + pad, ry + s(10), name_w.min(tw), s(22));
                crate::form::label(&r.name, name_r);
                v.push(El::Text(name_r, r.name.clone(), Font::Body, Tone::Primary));
                v.push(El::Text(
                    Rect::new(x + pad + name_w.min(tw) + s(6), ry + s(12), s(90), s(20)),
                    kind_text.into(),
                    Font::Caption,
                    kind_tone,
                ));
                let lines = para_lines(ms, &r.desc, Font::Caption, tw);
                v.push(El::Para(
                    Rect::new(x + pad, ry + s(34), tw, lines * s(18) + s(2)),
                    r.desc,
                    Font::Caption,
                    Tone::Secondary,
                ));
                let cx = x + cw - pad - control_w;
                match r.control {
                    Control::Fixed => v.push(El::Right(
                        Rect::new(cx, ry + s(20), control_w, s(20)),
                        "✓".into(),
                        Font::Body,
                        Tone::Ok,
                    )),
                    Control::Toggle(item, on) => {
                        // Off is shown in yellow; the text ends 12 px left of the switch.
                        let good = on;
                        let sw = crate::form::toggle_rect(x + cw, ry + s(30), dpi);
                        v.push(El::Right(
                            Rect::new(cx, ry + s(20), sw.x - s(12) - cx, s(20)),
                            on_off(l, on),
                            Font::Body,
                            if good { Tone::Primary } else { Tone::Caution },
                        ));
                        v.push(El::Toggle(sw, GuardHit::Toggle(item), on, !busy_or_off));
                    }
                    Control::Limits(lines, which) => {
                        let label = tr(l, "編輯", "Edit");
                        let b = crate::form::row_end_rect(x + cw, ry + s(29), label, dpi, ms);
                        // One line per value, centred together on the button.
                        let n = lines.len() as i32;
                        let top = ry + s(30) - n * s(20) / 2;
                        for (k, text) in lines.into_iter().enumerate() {
                            v.push(El::Right(
                                Rect::new(cx, top + k as i32 * s(20), b.x - s(12) - cx, s(20)),
                                text,
                                Font::Caption,
                                Tone::Primary,
                            ));
                        }
                        v.push(El::Subtle(b, GuardHit::EditLimits(which), label.into(), !busy_or_off));
                    }
                    Control::Go(t, state, good) => {
                        let label = tr(l, "前往設定", "Settings");
                        let b = crate::form::row_end_rect(x + cw, ry + s(29), label, dpi, ms);
                        // Not the best setting (off, plain, old TLS…): in yellow.
                        v.push(El::Right(
                            Rect::new(cx, ry + s(20), b.x - s(12) - cx, s(20)),
                            state,
                            Font::Caption,
                            if good { Tone::Primary } else { Tone::Caution },
                        ));
                        v.push(El::Subtle(b, GuardHit::Go(t), label.into(), true));
                    }
                }
                ry += (s(44) + lines * s(18)).max(s(62));
                if i + 1 < n {
                    ry = seam(&mut v, x, ry, cw, dpi);
                }
            }
            y = end_card(&mut v, ci, ry + s(4)) + gap;
        }
        (v, y + s(24))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bridge::Asked;
    use nlm_fluent::frame::ApproxMeasure;

    #[test]
    fn rows_switches_and_limits() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = GuardPage::new(Lang::Zh);
        p.connected = true;
        assert!(p.build(panel, 96, &m).1 > 0);
        p.apply(UiEvent::Guard(Box::new((AppConfig::default(), GuardStatus::default()))));
        let (els, h) = p.build(panel, 96, &m);
        assert!(h > 1500);
        let toggles = els.iter().filter(|e| matches!(e, El::Toggle(..))).count();
        assert_eq!(toggles, 6);
        assert!(els
            .iter()
            .any(|e| matches!(e, El::Subtle(_, GuardHit::Go(Target::Network), ..))));
        // A switch saves at once (UAC), with the other settings unchanged.
        p.click(GuardHit::Toggle(Item::ArpPin));
        match p.cmds.last() {
            Some(UiCommand::ApplyConfig(_, c)) => match &**c {
                ConfigChange::Guard { guard, trust_fsd } => {
                    assert!(guard.arp_pin && guard.arp_watch && !*trust_fsd);
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        p.apply(UiEvent::NetworkApplied(Origin::Guard, Ok(vec![])));
        // The settings are read again after a save.
        p.apply(UiEvent::Guard(Box::new((AppConfig::default(), GuardStatus::default()))));
        // DHCP rate and starvation are one row with one Edit; the connection rate is its own.
        let edits: Vec<Limits> = els
            .iter()
            .filter_map(|e| match e {
                El::Subtle(_, GuardHit::EditLimits(w), ..) => Some(*w),
                _ => None,
            })
            .collect();
        assert_eq!(edits, vec![Limits::Dhcp, Limits::Connections]);
        let fields = |p: &GuardPage| -> Vec<GField> {
            p.modal(panel, 96, &m)
                .unwrap()
                .iter()
                .filter_map(|e| match e {
                    El::Input(_, f, ..) => Some(*f),
                    _ => None,
                })
                .collect()
        };
        p.click(GuardHit::EditLimits(Limits::Connections));
        assert_eq!(fields(&p), vec![GField::Connections]);
        p.click(GuardHit::Cancel);
        // Limits: a dialog; bad numbers are refused.
        p.click(GuardHit::EditLimits(Limits::Dhcp));
        assert_eq!(fields(&p), vec![GField::DhcpRate, GField::DhcpPerMac, GField::NewMacs]);
        p.form.refresh(GField::DhcpRate, "x");
        p.click(GuardHit::Save);
        assert!(matches!(p.result, Some(Err(_))));
        p.form.refresh(GField::DhcpRate, "5");
        p.click(GuardHit::Save);
        assert!(matches!(
            p.cmds.last(),
            Some(UiCommand::ApplyConfig(_, c)) if matches!(&**c, ConfigChange::Guard { guard, .. } if guard.dhcp_rate == 5)
        ));
        p.click(GuardHit::Go(Target::Sub(SetSub::Smtp)));
        assert_eq!(p.goto, Some(Target::Sub(SetSub::Smtp)));
    }

    /// A row's state text (開啟, 全部 50 / 秒…) ends left of its switch or button, with a gap:
    /// right-aligned text must not run under the control.
    #[test]
    fn row_text_clears_its_control() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let mut p = GuardPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Guard(Box::new((AppConfig::default(), GuardStatus::default()))));
        let (els, _) = p.build(panel, 96, &m);
        let controls: Vec<Rect> = els
            .iter()
            .filter_map(|e| match e {
                El::Toggle(r, ..) | El::Subtle(r, ..) => Some(*r),
                _ => None,
            })
            .collect();
        let mut checked = 0;
        for e in &els {
            let El::Right(r, t, ..) = e else { continue };
            for c in &controls {
                let same_row = r.y < c.y + c.h && c.y < r.y + r.h;
                if same_row {
                    checked += 1;
                    assert!(r.x + r.w <= c.x - 8, "{t:?} {r:?} runs into {c:?}");
                }
            }
        }
        assert!(checked >= 8, "{checked}");
    }

    /// The time server's protections are listed read-only (always on), with a link to its
    /// settings showing whether it is on.
    #[test]
    fn time_server_section() {
        let p = GuardPage::new(Lang::Zh);
        let mut c = AppConfig::default();
        let secs = p.sections(&c, &GuardStatus::default());
        let ntp = secs.iter().find(|s| s.title.contains("NTP")).expect("an NTP section");
        let fixed = ntp.rows.iter().filter(|r| matches!(r.control, Control::Fixed)).count();
        assert!(fixed >= 4, "{fixed}");
        assert!(ntp.rows.iter().all(|r| matches!(r.kind, Kind::Always)));
        assert!(ntp.rows.iter().any(|r| r.name.contains("放大")));
        assert!(ntp.rows.iter().any(|r| r.name.contains("未同步")));
        let link = |secs: &[Section]| {
            secs.iter().find(|s| s.title.contains("NTP")).and_then(|s| {
                s.rows.iter().find_map(|r| match &r.control {
                    Control::Go(Target::Sub(SetSub::Ntp), v, on) => Some((v.clone(), *on)),
                    _ => None,
                })
            })
        };
        assert_eq!(link(&secs), Some(("關閉".to_string(), false)));
        c.ntp.enabled = true;
        assert_eq!(
            link(&p.sections(&c, &GuardStatus::default())),
            Some(("開啟".to_string(), true))
        );
    }

    /// The settings read and a save under way.
    /// Whether `p` is waiting for the answer to a save (for the control center's tests).
    pub(crate) fn is_saving(p: &GuardPage) -> bool {
        p.busy
    }

    pub(crate) fn saving() -> GuardPage {
        let mut p = GuardPage::new(Lang::Zh);
        p.connected = true;
        p.apply(UiEvent::Guard(Box::new((AppConfig::default(), GuardStatus::default()))));
        p.click(GuardHit::Toggle(Item::ArpPin));
        assert!(p.busy);
        p
    }

    /// S10: another page's answer to its save is not this page's.
    #[test]
    fn another_pages_answer_is_not_this_pages() {
        let mut p = saving();
        for other in Origin::ALL.into_iter().filter(|o| *o != Origin::Guard) {
            p.apply(UiEvent::NetworkApplied(other, Err("another page".into())));
        }
        assert!(p.busy && p.result.is_none());
        p.apply(UiEvent::NetworkApplied(Origin::Guard, Err("已取消".into())));
        assert!(!p.busy);
        assert_eq!(p.result, Some(Err("已取消".into())));
    }

    /// I5: every save ends with its own answer, so an error arriving meanwhile is another
    /// request's: the page goes on saving and then shows what its save answered. (Saving is
    /// the only thing this page waits for.)
    #[test]
    fn an_error_is_not_the_answer_to_a_save() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let texts = |p: &GuardPage| -> Vec<String> {
            p.build(panel, 96, &m)
                .0
                .into_iter()
                .filter_map(|e| match e {
                    El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t),
                    _ => None,
                })
                .collect()
        };
        let mut p = saving();
        for kind in Asked::ALL {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert!(p.busy && p.result.is_none());
        assert!(!texts(&p).iter().any(|x| x.contains("pipe")));
        // Still saving: the switches wait.
        let (els, _) = p.build(panel, 96, &m);
        assert!(els.iter().all(|e| !matches!(e, El::Toggle(_, _, _, true))));
        p.apply(UiEvent::NetworkApplied(Origin::Guard, Err("已取消".into())));
        assert!(!p.busy);
        assert!(texts(&p).iter().any(|x| x == "已取消"));
    }

    /// A failed read is said so with "read again"; what saves settings is greyed and does
    /// nothing until a read succeeds, and no default is shown as if it had been read.
    #[test]
    fn a_failed_read_is_shown_and_can_be_retried() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        let texts = |els: &[El<GuardHit, GField>]| -> Vec<String> {
            els.iter()
                .filter_map(|e| match e {
                    El::Text(_, t, ..) | El::Para(_, t, ..) => Some(t.clone()),
                    _ => None,
                })
                .collect()
        };
        let retry = |els: &[El<GuardHit, GField>]| {
            els.iter().find_map(|e| match e {
                El::Subtle(r, GuardHit::Reload, label, on) => Some((*r, label.clone(), *on)),
                _ => None,
            })
        };
        // The enabled state of everything that saves.
        let saving = |els: &[El<GuardHit, GField>]| -> Vec<bool> {
            els.iter()
                .filter_map(|e| match e {
                    El::Toggle(_, GuardHit::Toggle(_), _, on) => Some(*on),
                    El::Subtle(_, GuardHit::EditLimits(_), _, on) => Some(*on),
                    _ => None,
                })
                .collect()
        };
        let loads = |p: &GuardPage| p.cmds.iter().filter(|c| **c == UiCommand::LoadGuard).count();
        let saves = |p: &GuardPage| p.cmds.iter().any(|c| matches!(c, UiCommand::ApplyConfig(..)));
        for (lang, want, button) in [
            (Lang::Zh, "無法讀取：pipe", "重新讀取"),
            (Lang::En, "Cannot read: pipe", "Read again"),
            (Lang::Ja, "読み取れません：pipe", "再読み込み"),
        ] {
            // The very first read fails.
            let mut p = GuardPage::new(lang);
            p.connected = true;
            p.load();
            p.apply(UiEvent::Error(Asked::Guard, "pi\u{202E}pe".into()));
            let els = p.build(panel, 96, &m).0;
            let shown = texts(&els);
            assert!(shown.iter().any(|t| t == want), "{shown:?}");
            assert!(!shown.iter().any(|t| t == tr(lang, "載入中…", "Loading…")));
            let (r, label, on) = retry(&els).expect("a retry button");
            assert!((label.as_str(), on) == (button, true));
            assert!(
                !els.iter().any(|e| matches!(e, El::Toggle(..))),
                "no default on a switch"
            );

            for h in [
                GuardHit::Toggle(Item::RogueDhcp),
                GuardHit::Toggle(Item::ArpWatch),
                GuardHit::Toggle(Item::UnknownDevice),
                GuardHit::Toggle(Item::ArpPin),
                GuardHit::Toggle(Item::StrictMac),
                GuardHit::Toggle(Item::TrustFsd),
                GuardHit::EditLimits(Limits::Dhcp),
                GuardHit::EditLimits(Limits::Connections),
                GuardHit::Save,
            ] {
                p.click(h);
            }
            assert!(!saves(&p) && p.modal(panel, 96, &m).is_none());
            assert_eq!(
                p.page_hit(r.x + 3, r.y + 3, panel, 96, &m),
                Some(crate::form::Hit::Do(GuardHit::Reload))
            );
            p.click(GuardHit::Reload);
            p.click(GuardHit::Reload);
            assert_eq!(loads(&p), 2, "one read at a time");
            // The message stays until the answer; the button waits.
            let els = p.build(panel, 96, &m).0;
            assert!(texts(&els).iter().any(|t| t == want) && !retry(&els).unwrap().2);
            p.apply(UiEvent::Guard(Box::default()));
            let els = p.build(panel, 96, &m).0;
            assert!(!texts(&els).iter().any(|t| t == want) && retry(&els).is_none());
            assert!(!saving(&els).is_empty() && saving(&els).iter().all(|on| *on));
            // Being read again: the same look, but nothing is saved from the old copy.
            p.load();
            assert!(saving(&p.build(panel, 96, &m).0).iter().all(|on| *on));
            for h in [
                GuardHit::Toggle(Item::RogueDhcp),
                GuardHit::Toggle(Item::ArpWatch),
                GuardHit::Toggle(Item::UnknownDevice),
                GuardHit::Toggle(Item::ArpPin),
                GuardHit::Toggle(Item::StrictMac),
                GuardHit::Toggle(Item::TrustFsd),
                GuardHit::EditLimits(Limits::Dhcp),
                GuardHit::EditLimits(Limits::Connections),
                GuardHit::Save,
            ] {
                p.click(h);
            }
            assert!(!saves(&p) && p.modal(panel, 96, &m).is_none());
            // That read fails: what was read stays, what would save it is greyed.
            p.apply(UiEvent::Error(Asked::Guard, "pipe".into()));
            let els = p.build(panel, 96, &m).0;
            assert!(retry(&els).unwrap().2);
            assert!(!saving(&els).is_empty() && saving(&els).iter().all(|on| !*on));
            for h in [
                GuardHit::Toggle(Item::RogueDhcp),
                GuardHit::Toggle(Item::ArpWatch),
                GuardHit::Toggle(Item::UnknownDevice),
                GuardHit::Toggle(Item::ArpPin),
                GuardHit::Toggle(Item::StrictMac),
                GuardHit::Toggle(Item::TrustFsd),
                GuardHit::EditLimits(Limits::Dhcp),
                GuardHit::EditLimits(Limits::Connections),
                GuardHit::Save,
            ] {
                p.click(h);
            }
            assert!(!saves(&p) && p.modal(panel, 96, &m).is_none());
            // Not connected: "read again" cannot be used.
            p.connected = false;
            assert!(!retry(&p.build(panel, 96, &m).0).unwrap().2);
        }
    }

    /// A read that fails while a save is under way is noted, and the save goes on.
    #[test]
    fn a_failed_read_does_not_end_a_save() {
        let mut p = saving();
        p.load();
        p.apply(UiEvent::Error(Asked::Guard, "pipe".into()));
        assert!(p.busy && p.result.is_none());
        assert_eq!(p.reading.error(), Some("pipe"));
        p.apply(UiEvent::NetworkApplied(Origin::Guard, Err("no".into())));
        assert!(!p.busy && p.result == Some(Err("no".into())));
    }

    /// Another page's failed read is not shown here.
    #[test]
    fn only_its_own_failed_read_is_shown() {
        let mut p = GuardPage::new(Lang::Zh);
        p.connected = true;
        p.load();
        for kind in Asked::ALL.into_iter().filter(|k| *k != Asked::Guard) {
            p.apply(UiEvent::Error(kind, "pipe".into()));
        }
        assert_eq!(p.reading.error(), None);
        p.apply(UiEvent::Error(Asked::Guard, "pipe".into()));
        assert_eq!(p.reading.error(), Some("pipe"));
    }

    /// In the open limits dialog the message is there too, and its save waits for a read.
    #[test]
    fn a_failed_read_is_shown_in_the_dialog() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 700);
        for which in [Limits::Dhcp, Limits::Connections] {
            let mut p = GuardPage::new(Lang::Zh);
            p.connected = true;
            p.apply(UiEvent::Guard(Box::default()));
            p.click(GuardHit::EditLimits(which));
            p.load();
            p.apply(UiEvent::Error(Asked::Guard, "pipe".into()));
            p.cmds.clear();
            p.click(GuardHit::Save);
            assert_eq!(p.cmds, []);
            let els = p.modal(panel, 96, &m).unwrap();
            assert!(els
                .iter()
                .any(|e| matches!(e, El::Text(_, t, ..) if t == "無法讀取：pipe")));
            assert!(els
                .iter()
                .any(|e| matches!(e, El::Subtle(_, GuardHit::Reload, _, true))));
            assert!(els
                .iter()
                .any(|e| matches!(e, El::Confirm(_, GuardHit::Save, _, _, false))));
            p.click(GuardHit::Reload);
            assert_eq!(p.cmds, [UiCommand::LoadGuard]);
        }
    }

    /// The line of a failed read slides in and out: read before or not, and in the dialog.
    #[test]
    fn the_message_of_a_failed_read_slides() {
        for (read, limits) in [
            (true, None),
            (false, None),
            (true, Some(Limits::Dhcp)),
            (true, Some(Limits::Connections)),
        ] {
            crate::form::notice_checks::check(
                || {
                    let mut p = GuardPage::new(Lang::Zh);
                    p.connected = true;
                    if read {
                        p.apply(UiEvent::Guard(Box::default()));
                    }
                    if let Some(which) = limits {
                        p.click(GuardHit::EditLimits(which));
                        assert!(p.editing.is_some());
                    }
                    p
                },
                |p, why| {
                    p.load();
                    p.apply(UiEvent::Error(Asked::Guard, why.into()));
                },
                |p| {
                    p.load();
                    p.apply(UiEvent::Guard(Box::default()));
                },
                Some(GuardHit::Reload),
            );
        }
    }
}

#[cfg(test)]
mod layout_dump {
    use super::*;
    use crate::form::FormPage;
    use nlm_fluent::frame::{ApproxMeasure, Frame, Op};
    use nlm_fluent::theme::{Accent, Theme};

    /// Writes the page's boxes to /tmp/guard_layout.json for a layout check (not run by
    /// default: `cargo test layout_dump -- --ignored`).
    #[test]
    #[ignore]
    fn dump() {
        let m = ApproxMeasure { dpi: 96 };
        let panel = Rect::new(195, 0, 945, 2600);
        let mut p = GuardPage::new(Lang::Zh);
        p.connected = true;
        let mut st = GuardStatus::default();
        st.record(
            0,
            Finding::Spoofed {
                ip: "192.168.137.92".parse().unwrap(),
                expected: "00:08:9b:12:34:56".into(),
                seen: "aa:bb:cc:dd:ee:ff".into(),
            },
        );
        p.apply(UiEvent::Guard(Box::new((AppConfig::default(), st))));
        let mut f = Frame::default();
        let t = Theme::new(true, Accent::default());
        p.page_paint(&mut f, panel, 96, &t, &m, None, None);
        let mut out = Vec::new();
        for op in &f.ops {
            match op {
                Op::Text(x) => out.push(format!(
                    "{{\"k\":\"t\",\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"s\":{}}}",
                    x.rect.x,
                    x.rect.y,
                    x.rect.w,
                    x.rect.h,
                    serde_json::to_string(&x.text).unwrap()
                )),
                Op::RoundRect { rect, .. } | Op::Rect { rect, .. } => out.push(format!(
                    "{{\"k\":\"r\",\"x\":{},\"y\":{},\"w\":{},\"h\":{}}}",
                    rect.x, rect.y, rect.w, rect.h
                )),
                _ => {}
            }
        }
        std::fs::write("/tmp/guard_layout.json", format!("[{}]", out.join(","))).unwrap();
    }
}
