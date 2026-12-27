//! Messages between the control center (UI thread) and the service link (tokio thread).

use nlm_core::config::{
    AppConfig, NetworkConfig, NetworkMode, NtpConfig, Reservation, RetentionPolicy, SenderAccess, SmtpConfig,
    SnmpConfig, SyslogConfig, TlsSettings, WebhookConfig,
};
use nlm_core::net::{DhcpStatus, NetworkReport};
use nlm_core::netplan::Journal;
use nlm_core::notification::{Notification, Query, RetentionReport};
use nlm_core::smtp::{SmtpStatus, SyslogStatus};
use std::net::Ipv4Addr;

/// Requests the UI sends to the service.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    /// Save the control center's own preferences (handled on the UI thread); `true`: restart
    /// the control center to apply the language.
    SavePrefs(crate::prefs::Prefs, bool),
    /// Opens a web page in the default browser.
    OpenUrl(String),
    /// Everything the overview shows.
    LoadOverview,
    Load(Query),
    /// All of one notification whose body the list has only the beginning of
    /// ([`Notification::body_cut`]). Answered with [`UiEvent::InboxOpened`], or with
    /// [`UiEvent::InboxAnswered`] when it failed or the notification is gone.
    Open(i64),
    SetRead(Vec<i64>, bool),
    SetPinned(Vec<i64>, bool),
    Archive(Vec<i64>),
    Unarchive(Vec<i64>),
    Delete(Vec<i64>),
    MarkAllRead,
    /// Archive / delete everything the inbox filters match (pinned ones are not deleted).
    ArchiveMatching(Query),
    DeleteMatching(Query),
    LoadRetention,
    SetRetention(RetentionPolicy),
    ApplyRetention,
    /// Configuration, network report, journal and DHCP state for the direct-link page.
    LoadNetwork,
    /// Change one part of the configuration and apply it (runs `nlm-cli` elevated: UAC). The
    /// link merges the part into the configuration the service has now, so pages never
    /// overwrite each other's settings with stale copies.
    /// The answer ([`UiEvent::NetworkApplied`]) goes to the page that asked, named here.
    ApplyConfig(Origin, Box<ConfigChange>),
    /// Settings and state of the receivers (e-mail, syslog).
    LoadReceivers,
    /// Replace the receivers' TLS certificate (runs `nlm-cli cert renew` elevated: UAC).
    RenewCertificate,
    /// Forwarding configuration and delivery counts.
    LoadForward,
    /// Send a test message through a saved channel.
    /// A test message through a channel as it is in the draft (saved or not); the typed
    /// secret if there is one.
    TestChannel(Box<nlm_core::forward::Channel>, Option<String>),
    /// An operation of a page. Answered on every path, success included, with
    /// [`UiEvent::Operated`] for the page named here.
    Operate(Origin, Operation),
    /// UPS configuration, state and history of the last `hours`.
    LoadUps(u32),
    /// UPS history between two times (a zoomed chart).
    LoadUpsRange(i64, i64),
    UpsTest {
        host: String,
        port: u16,
        ups: String,
        username: String,
        /// None: the stored password.
        password: Option<String>,
        /// Only list the UPS on the server (the name search); answered with UpsNames.
        names_only: bool,
    },
    UpsScan(String),
    UpsCommands,
    /// Runs `nlm-cli ups run <cmd>` elevated (UAC).
    UpsRun(String),
    /// Forget the runtime learned from discharges (elevated, through UAC).
    ResetUpsCalibration,
    /// Cancel the countdown from the tray, where no page shows the outcome (a page sends
    /// [`UiCommand::Operate`]).
    CancelShutdown,
    /// NAS configuration and state.
    LoadNas,
    /// The configuration and the protection status for the network protection page.
    LoadGuard,
    NasTest {
        url: String,
        /// None: the stored one.
        username: Option<String>,
        password: Option<String>,
        verify_tls: bool,
    },
    /// Update settings and the latest release.
    LoadUpdates,
    CheckUpdate,
    /// Download and verify, then start the installer (UAC).
    InstallUpdate,
}

/// The page that saves settings. Saves are answered one by one, possibly after the user
/// has gone on to another page and saved there too: each answer names its page. The UPS
/// and the NAS have two instances each (the state page and the one under Settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Network,
    Receivers,
    Forward,
    Ups,
    UpsSettings,
    Nas,
    NasSettings,
    Guard,
    About,
}

#[cfg(test)]
impl Origin {
    pub const ALL: [Origin; 9] = [
        Origin::Network,
        Origin::Receivers,
        Origin::Forward,
        Origin::Ups,
        Origin::UpsSettings,
        Origin::Nas,
        Origin::NasSettings,
        Origin::Guard,
        Origin::About,
    ];
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ConfigChange {
    Network(NetworkConfig),
    Receivers {
        smtp: SmtpConfig,
        syslog: SyslogConfig,
        snmp: SnmpConfig,
        webhook: WebhookConfig,
        ntp: NtpConfig,
        senders: SenderAccess,
        tls: TlsSettings,
        secrets: Secrets,
    },
    Ups {
        ups: nlm_core::ups::UpsConfig,
        password: Option<Option<String>>,
    },
    Nas {
        nas: nlm_core::nas::NasConfig,
        /// The account: encrypted store only (Some(Some) set, Some(None) clear, None keep).
        username: Option<Option<String>>,
        password: Option<Option<String>>,
    },
    Updates(nlm_core::update::UpdateConfig),
    /// Network protection settings, and whether a NUT forced shutdown is obeyed on line power.
    Guard {
        guard: nlm_core::guard::GuardConfig,
        trust_fsd: bool,
    },
    Forward {
        forward: nlm_core::forward::ForwardConfig,
        /// Channel secrets: Some(value) set, None clear.
        secrets: Vec<(String, Option<String>)>,
    },
}

/// Password changes that travel with a configuration change but are stored only in the
/// encrypted store: Some(Some) set, Some(None) clear, None keep.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Secrets {
    pub smtp: Option<Option<String>>,
    pub snmp_auth: Option<Option<String>>,
    pub snmp_priv: Option<Option<String>>,
    pub webhook_token: Option<Option<String>>,
    pub ups: Option<Option<String>>,
    pub nas: Option<Option<String>>,
    pub nas_user: Option<Option<String>>,
    /// Channel secrets ("forward_secrets" in the CLI's file).
    pub forward: Vec<(String, Option<String>)>,
}

impl Secrets {
    /// The top-level fields of the CLI's apply-config file.
    pub fn fields(self) -> Vec<(&'static str, Option<String>)> {
        [
            ("smtp_password", self.smtp),
            ("snmp_auth_password", self.snmp_auth),
            ("snmp_priv_password", self.snmp_priv),
            ("webhook_token", self.webhook_token),
            ("ups_password", self.ups),
            ("nas_username", self.nas_user),
            ("nas_password", self.nas),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect()
    }
}

impl ConfigChange {
    /// Puts this part into `cfg`; returns the password changes, which never go into the
    /// configuration (the CLI stores them in the encrypted store).
    pub fn merge_into(self, cfg: &mut AppConfig) -> Secrets {
        match self {
            ConfigChange::Network(n) => {
                cfg.network = n;
                Secrets::default()
            }
            ConfigChange::Receivers {
                smtp,
                syslog,
                snmp,
                webhook,
                ntp,
                senders,
                tls,
                secrets,
            } => {
                cfg.ntp = ntp;
                cfg.smtp = smtp;
                cfg.syslog = syslog;
                cfg.snmp = snmp;
                cfg.webhook = webhook;
                cfg.senders = senders;
                cfg.tls = tls;
                secrets
            }
            ConfigChange::Ups { ups, password } => {
                cfg.ups = ups;
                Secrets {
                    ups: password,
                    ..Default::default()
                }
            }
            ConfigChange::Nas {
                nas,
                username,
                password,
            } => {
                cfg.nas = nas;
                Secrets {
                    nas: password,
                    nas_user: username,
                    ..Default::default()
                }
            }
            ConfigChange::Updates(u) => {
                cfg.updates = u;
                Secrets::default()
            }
            ConfigChange::Guard { guard, trust_fsd } => {
                cfg.guard = guard;
                cfg.ups.shutdown.trust_fsd = trust_fsd;
                Secrets::default()
            }
            ConfigChange::Forward { forward, secrets } => {
                cfg.forward = forward;
                Secrets {
                    forward: secrets,
                    ..Default::default()
                }
            }
        }
    }
}

/// What the settings page shows about the receivers.
#[derive(Debug, Clone, PartialEq)]
pub struct ReceiversView {
    pub smtp: SmtpConfig,
    pub syslog: SyslogConfig,
    pub snmp: SnmpConfig,
    pub webhook: WebhookConfig,
    pub ntp: NtpConfig,
    pub senders: SenderAccess,
    pub tls: TlsSettings,
    /// The fixed addresses of the DHCP settings (the default allowed senders).
    pub reservations: Vec<Reservation>,
    /// The direct link's mode and host address (where the NAS must send to).
    pub mode: NetworkMode,
    pub host: Ipv4Addr,
    pub smtp_status: SmtpStatus,
    pub syslog_status: SyslogStatus,
    pub snmp_status: SyslogStatus,
    pub webhook_status: SyslogStatus,
    pub ntp_status: SyslogStatus,
}

/// What the forwarding page shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ForwardView {
    pub config: nlm_core::forward::ForwardConfig,
    pub status: nlm_core::forward::ForwardStatus,
    /// Where notifications come from (shown above the channels).
    pub receivers: Receivers,
}

/// The receivers' state, for the forwarding page.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Receivers {
    pub smtp: Option<SmtpStatus>,
    pub syslog: Option<SyslogStatus>,
    pub snmp: Option<SyslogStatus>,
    pub webhook: Option<SyslogStatus>,
}

/// Everything the direct-link page shows.
#[derive(Debug, Clone, PartialEq)]
pub struct NetView {
    pub config: AppConfig,
    pub report: NetworkReport,
    pub journal: Journal,
    pub dhcp: DhcpStatus,
}

/// What a page asks the service to do, besides changing settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Cancel the UPS shutdown countdown.
    CancelShutdown,
    /// Read the NAS now.
    RefreshNas,
    /// Queue all failed deliveries again.
    RetryDeliveries,
}

#[cfg(test)]
impl Operation {
    pub const ALL: [Operation; 3] = [
        Operation::CancelShutdown,
        Operation::RefreshNas,
        Operation::RetryDeliveries,
    ];
}

/// The kind of request a [`UiEvent::Error`] answers. Every page sees every error and takes
/// only the kinds it sends itself; a save, a test and the other requests with an answer of
/// their own never fail through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Asked {
    /// Reading, changing or running the retention policy.
    Retention,
    /// `LoadNetwork`.
    Network,
    /// `LoadReceivers`.
    Receivers,
    /// `LoadForward`.
    Forward,
    /// The settings and the state of `LoadUps` (its history: [`UiEvent::UpsHistoryFailed`]).
    Ups,
    /// `LoadNas`.
    Nas,
    /// `LoadGuard`.
    Guard,
    /// `LoadUpdates`.
    Updates,
    /// Requests no page waits for (the tray's).
    #[default]
    Other,
}

#[cfg(test)]
impl Asked {
    pub const ALL: [Asked; 9] = [
        Asked::Retention,
        Asked::Network,
        Asked::Receivers,
        Asked::Forward,
        Asked::Ups,
        Asked::Nas,
        Asked::Guard,
        Asked::Updates,
        Asked::Other,
    ];
}

/// Answers and data for the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    /// The whole configuration (read-only view of every protocol) and the protection status.
    Guard(Box<(AppConfig, nlm_core::guard::GuardStatus)>),
    /// The list for the inbox page's current query.
    Inbox(Vec<Notification>),
    /// The answer to [`UiCommand::Open`].
    InboxOpened(Box<Notification>),
    /// The retention policy stored by the service.
    Retention(RetentionPolicy),
    /// Result of "run now".
    RetentionApplied(RetentionReport),
    /// A request that has no answer of its own failed (reads, inbox and retention
    /// requests): which kind, and why. Shown by the page that sends that kind.
    Error(Asked, String),
    Network(Box<NetView>),
    /// Result of ApplyConfig, for the page that asked: the steps done, or why it failed /
    /// was cancelled.
    NetworkApplied(Origin, Result<Vec<String>, String>),
    /// How a request of the notification center ended (the request itself, so that the page
    /// knows what to undo). It comes before the list that follows a change; for a `Load`, or
    /// when only that list failed (then as a `Load`), it is about the list.
    InboxAnswered(Box<UiCommand>, Result<(), String>),
    /// Result of [`UiCommand::Operate`], for the page that asked.
    Operated(Origin, Result<(), String>),
    Receivers(Box<ReceiversView>),
    /// A receiver's state changed (pushed by the service).
    SmtpStatus(SmtpStatus),
    SyslogStatus(SyslogStatus),
    SnmpStatus(SyslogStatus),
    WebhookStatus(SyslogStatus),
    NtpStatus(SyslogStatus),
    /// Result of RenewCertificate: the new fingerprint, or why it failed / was cancelled.
    CertificateRenewed(Result<String, String>),
    /// The DHCP server's state changed (pushed by the service).
    Dhcp(DhcpStatus),
    Forward(Box<ForwardView>),
    /// Delivery counts changed (pushed by the service).
    ForwardStatus(nlm_core::forward::ForwardStatus),
    /// Result of TestChannel.
    ChannelTested(String, Result<(), String>),
    Ups(Box<UpsView>),
    UpsStatus(Box<nlm_core::ups::UpsStatus>),
    UpsHistory(Vec<nlm_core::ups::UpsSample>, nlm_core::ups::UpsStats),
    /// The history could not be read (the range of `LoadUps`, or `LoadUpsRange`): why. The
    /// settings and the state are answered apart from it.
    UpsHistoryFailed(String),
    /// The last hour of history: the start of the live trend.
    UpsRecent(Vec<nlm_core::ups::UpsSample>),
    UpsTested(Result<Vec<String>, String>),
    UpsScanned(Result<Vec<String>, String>),
    /// UPS names on a server (the name search).
    UpsNames(Result<Vec<String>, String>),
    UpsCommands(Result<Vec<String>, String>),
    UpsRan(Result<(), String>),
    /// Result of [`UiCommand::ResetUpsCalibration`].
    UpsCalibrationReset(Result<Vec<String>, String>),
    Nas(Box<NasView>),
    NasStatus(Box<nlm_core::nas::NasStatus>),
    NasTested(Result<Box<nlm_core::nas::NasStatus>, String>),
    Updates(nlm_core::update::UpdateConfig),
    UpdateChecked(Result<nlm_core::update::UpdateInfo, String>),
    /// The installer was started, or why not.
    UpdateInstalled(Result<String, String>),
    Overview(Box<OverviewData>),
}

/// What the overview page shows (each part may be missing when its request failed).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OverviewData {
    pub mode: NetworkMode,
    pub host: Option<Ipv4Addr>,
    pub reservations: Vec<Reservation>,
    pub dhcp: Option<DhcpStatus>,
    pub nas: Option<nlm_core::nas::NasStatus>,
    pub nas_enabled: bool,
    pub ups: Option<nlm_core::ups::UpsStatus>,
    pub ups_enabled: bool,
    /// The last 24 hours of UPS samples (for the small chart).
    pub ups_history: Vec<nlm_core::ups::UpsSample>,
    pub forward: Option<nlm_core::forward::ForwardStatus>,
    pub rules: usize,
    pub smtp: Option<SmtpStatus>,
    pub syslog: Option<SyslogStatus>,
    pub snmp: Option<SyslogStatus>,
    pub webhook: Option<SyslogStatus>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpsView {
    pub config: nlm_core::ups::UpsConfig,
    pub status: nlm_core::ups::UpsStatus,
    /// The direct link's host address (for the server search).
    pub host: Ipv4Addr,
    /// Fixed addresses of the direct link (the NAS is usually the NUT server).
    pub reservations: Vec<Reservation>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NasView {
    pub config: nlm_core::nas::NasConfig,
    pub status: nlm_core::nas::NasStatus,
    /// Fixed addresses of the direct link (the NAS).
    pub reservations: Vec<Reservation>,
}
