//! Connection to the service: keeps a subscription open (reconnecting every 5 s), shows
//! toasts, publishes the status and data for the UI, and executes UI commands.

use crate::bridge::{ForwardView, NasView, NetView, OverviewData, ReceiversView, UiCommand, UiEvent, UpsView};
use crate::text::{tr, Lang};
use crate::{toast, tray};
use nlm_core::config::AppConfig;
use nlm_core::notification::{Counts, Query};
use nlm_ipc::{pipe, Client, Event, IpcError, Request, Response, PROTOCOL_VERSION};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Debug)]
pub enum Command {
    /// From the tray menu.
    MarkAllRead,
    /// From the control center.
    Ui(UiCommand),
    /// Something changed in the service: refresh the list the control center shows.
    Reload,
    /// The control center closed: stop refreshing its list.
    CloseInbox,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Status {
    pub connected: bool,
    pub counts: Counts,
}

const DISCONNECTED: Status = Status {
    connected: false,
    counts: Counts {
        inbox: 0,
        unread: 0,
        archived: 0,
    },
};

static STATUS: Mutex<Status> = Mutex::new(DISCONNECTED);
static SENDER: OnceLock<UnboundedSender<Command>> = OnceLock::new();
/// Development mode (talks to `nlm-service --console`); the elevated helper needs it too.
static DEV: OnceLock<bool> = OnceLock::new();

/// Development mode (`--dev`).
pub fn dev() -> bool {
    DEV.get().copied().unwrap_or(false)
}
/// Data and answers waiting for the control center.
static EVENTS: Mutex<Vec<UiEvent>> = Mutex::new(Vec::new());

/// The latest NAS and UPS state, for the jump list (None while not connected).
static DEVICES: Mutex<(Option<nlm_core::nas::NasStatus>, Option<nlm_core::ups::UpsStatus>)> = Mutex::new((None, None));

pub fn devices() -> (Option<nlm_core::nas::NasStatus>, Option<nlm_core::ups::UpsStatus>) {
    DEVICES.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn set_device(nas: Option<nlm_core::nas::NasStatus>, ups: Option<nlm_core::ups::UpsStatus>) {
    let mut d = DEVICES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(n) = nas {
        d.0 = Some(n);
    }
    if let Some(u) = ups {
        // The event list is not needed here.
        d.1 = Some(nlm_core::ups::UpsStatus {
            events: Vec::new(),
            ..u
        });
    }
    drop(d);
    tray::post_jump_list();
}

pub fn status() -> Status {
    *STATUS.lock().unwrap_or_else(|p| p.into_inner())
}

fn set_status(s: Status) {
    *STATUS.lock().unwrap_or_else(|p| p.into_inner()) = s;
    tray::post_status_changed();
}

/// Sends a command to the link thread (any thread).
pub fn send(cmd: Command) {
    if let Some(tx) = SENDER.get() {
        let _ = tx.send(cmd);
    }
}

/// Everything published for the UI since the last call.
pub fn take_events() -> Vec<UiEvent> {
    std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|p| p.into_inner()))
}

fn publish(ev: UiEvent) {
    let mut q = EVENTS.lock().unwrap_or_else(|p| p.into_inner());
    // Only the newest list / DHCP state matters (the queue must not grow while the control
    // center is closed).
    if matches!(ev, UiEvent::Inbox(_)) {
        q.retain(|e| !matches!(e, UiEvent::Inbox(_)));
    }
    if matches!(ev, UiEvent::Dhcp(_)) {
        q.retain(|e| !matches!(e, UiEvent::Dhcp(_)));
    }
    if matches!(ev, UiEvent::SmtpStatus(_)) {
        q.retain(|e| !matches!(e, UiEvent::SmtpStatus(_)));
    }
    if matches!(ev, UiEvent::SyslogStatus(_)) {
        q.retain(|e| !matches!(e, UiEvent::SyslogStatus(_)));
    }
    if matches!(ev, UiEvent::SnmpStatus(_)) {
        q.retain(|e| !matches!(e, UiEvent::SnmpStatus(_)));
    }
    if matches!(ev, UiEvent::UpsStatus(_)) {
        q.retain(|e| !matches!(e, UiEvent::UpsStatus(_)));
    }
    if matches!(ev, UiEvent::NasStatus(_)) {
        q.retain(|e| !matches!(e, UiEvent::NasStatus(_)));
    }
    if matches!(ev, UiEvent::ForwardStatus(_)) {
        q.retain(|e| !matches!(e, UiEvent::ForwardStatus(_)));
    }
    if matches!(ev, UiEvent::WebhookStatus(_)) {
        q.retain(|e| !matches!(e, UiEvent::WebhookStatus(_)));
    }
    q.push(ev);
    drop(q);
    tray::post_status_changed();
}

pub fn start(dev: bool) {
    let (tx, rx) = unbounded_channel();
    let _ = SENDER.set(tx);
    let _ = DEV.set(dev);
    let lang = tray::lang();
    std::thread::spawn(move || {
        // SAFETY: initializes COM (MTA) for this thread; WinRT toasts need it.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("tokio: {e}");
                return;
            }
        };
        rt.block_on(run(pipe::pipe_name(dev), lang, rx));
    });
}

async fn run(name: String, lang: Lang, rx: UnboundedReceiver<Command>) {
    tokio::spawn(commands(name.clone(), lang, rx));
    loop {
        if let Err(e) = subscription(&name, lang).await {
            eprintln!("service link: {e}");
        }
        set_status(DISCONNECTED);
        *DEVICES.lock().unwrap_or_else(|p| p.into_inner()) = (None, None);
        tray::post_jump_list();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn subscription(name: &str, lang: Lang) -> Result<(), IpcError> {
    let mut c = Client::new(pipe::connect(name).await?);
    c.call(Request::Hello {
        client: "nlm-manager".into(),
        protocol: PROTOCOL_VERSION,
    })
    .await?;
    if let Response::Counts(k) = c.call(Request::Counts).await? {
        set_status(Status {
            connected: true,
            counts: k,
        });
    }
    // The jump list's first lines, before any change arrives.
    let nas = match c.call(Request::NasStatus).await {
        Ok(Response::Nas(n)) => Some(*n),
        _ => None,
    };
    let ups = match c.call(Request::UpsStatus).await {
        Ok(Response::Ups(u)) => Some(*u),
        _ => None,
    };
    set_device(nas, ups);
    c.call(Request::Subscribe).await?;
    // The list may be stale after a reconnect.
    send(Command::Reload);
    loop {
        match c.next_event().await? {
            Event::Notification(n) => {
                if !n.read && !n.tags.iter().any(|t| t == nlm_core::forward::QUIET_TAG) {
                    if let Err(e) = toast::show(lang, &n) {
                        eprintln!("toast: {e}");
                    }
                }
            }
            Event::Dhcp(st) => publish(UiEvent::Dhcp(st)),
            Event::Smtp(st) => publish(UiEvent::SmtpStatus(st)),
            Event::Syslog(st) => publish(UiEvent::SyslogStatus(st)),
            Event::Snmp(st) => publish(UiEvent::SnmpStatus(st)),
            Event::Webhook(st) => publish(UiEvent::WebhookStatus(st)),
            Event::Forward(st) => publish(UiEvent::ForwardStatus(st)),
            Event::Ups(st) => {
                set_device(None, Some((*st).clone()));
                publish(UiEvent::UpsStatus(st))
            }
            Event::Nas(st) => {
                set_device(Some((*st).clone()), None);
                publish(UiEvent::NasStatus(st))
            }
            Event::Counts(k) => {
                set_status(Status {
                    connected: true,
                    counts: k,
                });
                // Counts follow every change (new, read, deleted…): refresh the open list.
                send(Command::Reload);
            }
        }
    }
}

/// What one command needs done.
#[derive(Default)]
struct Plan {
    request: Option<Request>,
    /// Reload the inbox list afterwards.
    reload: bool,
    /// Read the retention policy afterwards.
    retention: bool,
    /// The UI is waiting for an answer: report a failure to connect.
    from_ui: bool,
}

fn plan(cmd: Command, query: &mut Option<Query>) -> Plan {
    let ui = |request: Request| Plan {
        request: Some(request),
        reload: true,
        from_ui: true,
        ..Default::default()
    };
    match cmd {
        Command::MarkAllRead => Plan {
            request: Some(Request::MarkAllRead),
            ..Default::default()
        },
        Command::Reload => Plan {
            reload: true,
            ..Default::default()
        },
        Command::CloseInbox => {
            *query = None;
            Plan::default()
        }
        Command::Ui(u) => match u {
            // Handled on the UI thread (center.rs); never sent here.
            UiCommand::SavePrefs(..) => Plan::default(),
            UiCommand::Load(q) => {
                *query = Some(q);
                Plan {
                    reload: true,
                    from_ui: true,
                    ..Default::default()
                }
            }
            UiCommand::SetRead(ids, read) => ui(Request::SetRead { ids, read }),
            UiCommand::SetPinned(ids, pinned) => ui(Request::SetPinned { ids, pinned }),
            UiCommand::Archive(ids) => ui(Request::Archive { ids }),
            UiCommand::Unarchive(ids) => ui(Request::Unarchive { ids }),
            UiCommand::Delete(ids) => ui(Request::Delete { ids }),
            UiCommand::ArchiveMatching(q) => ui(Request::ArchiveMatching(q)),
            UiCommand::DeleteMatching(q) => ui(Request::DeleteMatching(q)),
            UiCommand::MarkAllRead => ui(Request::MarkAllRead),
            UiCommand::ApplyRetention => ui(Request::ApplyRetention),
            // Handled before planning (several requests / an elevated helper).
            UiCommand::LoadNetwork
            | UiCommand::ApplyConfig(_)
            | UiCommand::LoadReceivers
            | UiCommand::RenewCertificate
            | UiCommand::LoadForward
            | UiCommand::TestChannel(..)
            | UiCommand::LoadUps(_)
            | UiCommand::LoadUpsRange(..)
            | UiCommand::LoadOverview
            | UiCommand::OpenUrl(_)
            | UiCommand::UpsTest { .. }
            | UiCommand::UpsScan(_)
            | UiCommand::UpsCommands
            | UiCommand::UpsRun(_)
            | UiCommand::LoadNas
            | UiCommand::LoadGuard
            | UiCommand::NasTest { .. }
            | UiCommand::LoadUpdates
            | UiCommand::CheckUpdate
            | UiCommand::InstallUpdate => Plan::default(),
            UiCommand::CancelShutdown => Plan {
                request: Some(Request::CancelShutdown),
                ..Default::default()
            },
            UiCommand::NasRefresh => Plan {
                request: Some(Request::NasRefresh),
                ..Default::default()
            },
            UiCommand::RetryDeliveries => Plan {
                request: Some(Request::RetryDeliveries(None)),
                ..Default::default()
            },
            UiCommand::LoadRetention => Plan {
                retention: true,
                from_ui: true,
                ..Default::default()
            },
            // Read back what the service stored (it clamps values).
            UiCommand::SetRetention(p) => Plan {
                request: Some(Request::SetRetention(p)),
                retention: true,
                from_ui: true,
                ..Default::default()
            },
        },
    }
}

/// Executes commands on short-lived connections (never competing with the event stream) and
/// publishes the results for the control center.
async fn commands(name: String, lang: Lang, mut rx: UnboundedReceiver<Command>) {
    let mut query: Option<Query> = None;
    while let Some(cmd) = rx.recv().await {
        let cmd = match cmd {
            Command::Ui(UiCommand::LoadNetwork) => {
                load_network(&name, lang).await;
                continue;
            }
            Command::Ui(UiCommand::ApplyConfig(change)) => {
                let r = match current_config(&name, lang).await {
                    Ok(mut cfg) => {
                        let password = change.merge_into(&mut cfg);
                        let dev = DEV.get().copied().unwrap_or(false);
                        tokio::task::spawn_blocking(move || apply_elevated(&cfg, password, dev, lang))
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()))
                    }
                    Err(e) => Err(e),
                };
                publish(UiEvent::NetworkApplied(r));
                continue;
            }
            Command::Ui(UiCommand::RenewCertificate) => {
                let dev = DEV.get().copied().unwrap_or(false);
                let r = tokio::task::spawn_blocking(move || {
                    run_elevated(dev, lang, |res| format!("cert renew --result \"{}\"", res.display()))
                        .map(|lines| lines.into_iter().next().unwrap_or_default())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                publish(UiEvent::CertificateRenewed(r));
                continue;
            }
            Command::Ui(UiCommand::LoadReceivers) => {
                load_receivers(&name, lang).await;
                continue;
            }
            Command::Ui(
                c @ (UiCommand::LoadUps(_)
                | UiCommand::LoadUpsRange(..)
                | UiCommand::LoadOverview
                | UiCommand::OpenUrl(_)
                | UiCommand::UpsTest { .. }
                | UiCommand::UpsScan(_)
                | UiCommand::UpsCommands
                | UiCommand::UpsRun(_)
                | UiCommand::LoadNas
                | UiCommand::LoadGuard
                | UiCommand::NasTest { .. }
                | UiCommand::LoadUpdates
                | UiCommand::CheckUpdate
                | UiCommand::InstallUpdate),
            ) => {
                // Slow ones (tests, scans, downloads) run on their own.
                let (name, lang) = (name.clone(), lang);
                tokio::spawn(async move { device(c, &name, lang).await });
                continue;
            }
            Command::Ui(UiCommand::LoadForward) => {
                load_forward(&name, lang).await;
                continue;
            }
            Command::Ui(UiCommand::TestChannel(channel, secret)) => {
                let id = channel.id.clone();
                // Sending may take a while (mail servers): its own task, not blocking others.
                let (name, lang) = (name.clone(), lang);
                tokio::spawn(async move {
                    let r = async {
                        let pipe = pipe::connect(&name)
                            .await
                            .map_err(|_| tr(lang, "無法連線到服務", "Cannot reach the service").to_string())?;
                        let req = Request::TestChannelDraft {
                            channel: *channel,
                            secret,
                        };
                        match Client::new(pipe).call(req).await {
                            Ok(Response::Ok) => Ok(()),
                            Ok(Response::Error { message, .. }) => Err(message),
                            Ok(other) => Err(format!("{other:?}")),
                            Err(e) => Err(e.to_string()),
                        }
                    }
                    .await;
                    publish(UiEvent::ChannelTested(id, r));
                });
                continue;
            }
            other => other,
        };
        let mut p = plan(cmd, &mut query);
        // Coalesce queued reloads into this command.
        while let Ok(next) = rx.try_recv() {
            match next {
                Command::Reload => p.reload = true,
                other => {
                    // Keep real commands in order: handle them in the next iteration.
                    let _ = SENDER.get().map(|tx| tx.send(other));
                    break;
                }
            }
        }
        let Ok(pipe) = pipe::connect(&name).await else {
            if p.from_ui {
                publish(UiEvent::Error(
                    tr(lang, "無法連線到服務", "Cannot reach the service").into(),
                ));
            }
            continue;
        };
        let mut c = Client::new(pipe);
        if let Some(req) = p.request {
            match c.call(req).await {
                Ok(Response::Error { message, .. }) => publish(UiEvent::Error(message)),
                Ok(Response::Retention(r)) => publish(UiEvent::RetentionApplied(r)),
                Ok(_) => {}
                Err(e) => publish(UiEvent::Error(e.to_string())),
            }
        }
        if p.retention {
            match c.call(Request::GetConfig).await {
                Ok(Response::Config(cfg)) => publish(UiEvent::Retention(cfg.retention)),
                Ok(_) => {}
                Err(e) => publish(UiEvent::Error(e.to_string())),
            }
        }
        if let (true, Some(q)) = (p.reload, &query) {
            match c.call(Request::List(q.clone())).await {
                Ok(Response::Notifications(items)) => publish(UiEvent::Inbox(items)),
                Ok(_) => {}
                Err(e) => eprintln!("list failed: {e}"),
            }
        }
    }
}

async fn current_config(name: &str, lang: Lang) -> Result<AppConfig, String> {
    let pipe = pipe::connect(name)
        .await
        .map_err(|_| tr(lang, "無法連線到服務", "Cannot reach the service").to_string())?;
    match Client::new(pipe).call(Request::GetConfig).await {
        Ok(Response::Config(c)) => Ok(c),
        Ok(other) => Err(format!("{other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

/// One request on its own connection.
async fn ask(name: &str, lang: Lang, req: Request) -> Result<Response, String> {
    let pipe = pipe::connect(name)
        .await
        .map_err(|_| tr(lang, "無法連線到服務", "Cannot reach the service").to_string())?;
    match Client::new(pipe).call(req).await {
        Ok(Response::Error { message, .. }) => Err(message),
        Ok(r) => Ok(r),
        Err(e) => Err(e.to_string()),
    }
}

/// One request; errors stay in the answer (the caller looks at the code).
/// `Err` only when the service could not be reached; its refusals come back as
/// `Ok(Response::Error)` (`Client::call` turns them into `IpcError::Remote`).
async fn ask_raw(name: &str, req: Request) -> Result<Response, String> {
    let pipe = pipe::connect(name).await.map_err(|e| e.to_string())?;
    match Client::new(pipe).call(req).await {
        Ok(r) => Ok(r),
        Err(nlm_ipc::IpcError::Remote { code, message }) => Ok(Response::Error { code, message }),
        Err(e) => Err(e.to_string()),
    }
}

fn names(r: Result<Response, String>) -> Result<Vec<String>, String> {
    match r? {
        Response::Names(v) => Ok(v),
        other => Err(format!("{other:?}")),
    }
}

/// UPS, NAS and update commands.
async fn device(c: UiCommand, name: &str, lang: Lang) {
    match c {
        UiCommand::LoadUps(hours) => {
            let r: Result<(UpsView, Response), String> = async {
                let Response::Config(cfg) = ask(name, lang, Request::GetConfig).await? else {
                    return Err("unexpected answer".into());
                };
                let Response::Ups(status) = ask(name, lang, Request::UpsStatus).await? else {
                    return Err("unexpected answer".into());
                };
                let h = ask(name, lang, Request::UpsHistory { hours, max: 600 }).await?;
                // The live trend starts with the last hour already stored.
                if let Ok(Response::UpsHistory { samples, .. }) =
                    ask(name, lang, Request::UpsHistory { hours: 1, max: 600 }).await
                {
                    publish(UiEvent::UpsRecent(samples));
                }
                Ok((
                    UpsView {
                        config: cfg.ups,
                        status: *status,
                        host: cfg.network.host_address,
                        reservations: cfg.network.dhcp.reservations,
                    },
                    h,
                ))
            }
            .await;
            match r {
                Ok((v, h)) => {
                    publish(UiEvent::Ups(Box::new(v)));
                    if let Response::UpsHistory { samples, stats } = h {
                        publish(UiEvent::UpsHistory(samples, stats));
                    }
                }
                Err(e) => publish(UiEvent::Error(e)),
            }
        }
        UiCommand::LoadUpsRange(from, to) => {
            match ask(name, lang, Request::UpsHistoryRange { from, to, max: 600 }).await {
                Ok(Response::UpsHistory { samples, stats }) => publish(UiEvent::UpsHistory(samples, stats)),
                Ok(_) => publish(UiEvent::Error("unexpected answer".into())),
                Err(e) => publish(UiEvent::Error(e)),
            }
        }
        UiCommand::UpsTest {
            host,
            port,
            ups,
            username,
            password,
            names_only,
        } => {
            let r = ask(
                name,
                lang,
                Request::UpsTest {
                    host,
                    port,
                    ups,
                    username,
                    password,
                },
            )
            .await;
            publish(if names_only {
                UiEvent::UpsNames(names(r))
            } else {
                UiEvent::UpsTested(names(r))
            });
        }
        UiCommand::UpsScan(prefix) => publish(UiEvent::UpsScanned(names(
            ask(name, lang, Request::UpsScan(prefix)).await,
        ))),
        UiCommand::UpsCommands => publish(UiEvent::UpsCommands(names(ask(name, lang, Request::UpsCommands).await))),
        UiCommand::UpsRun(cmd) => {
            // Directly when this process holds a grant; otherwise once through UAC, which
            // also grants it (nlm-cli --grant) so the next commands need no prompt.
            let r = match ask_raw(name, Request::UpsRun(cmd.clone())).await {
                Ok(Response::Error {
                    code: nlm_ipc::protocol::ErrorCode::Forbidden,
                    ..
                }) => {
                    let dev = DEV.get().copied().unwrap_or(false);
                    let pid = std::process::id();
                    tokio::task::spawn_blocking(move || {
                        run_elevated(dev, lang, |res| {
                            format!("ups run {cmd} --grant {pid} --result \"{}\"", res.display())
                        })
                        .map(|_| ())
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
                }
                Ok(Response::Error { message, .. }) => Err(message),
                Ok(_) => Ok(()),
                Err(e) => Err(format!(
                    "{}（{e}）",
                    tr(lang, "無法連線到服務", "Cannot reach the service")
                )),
            };
            publish(UiEvent::UpsRan(r));
        }
        UiCommand::OpenUrl(url) => {
            if url.starts_with("http://") || url.starts_with("https://") {
                let _ = tokio::task::spawn_blocking(move || open_url(&url)).await;
            }
        }
        UiCommand::LoadOverview => {
            let mut o = OverviewData::default();
            if let Ok(Response::Config(cfg)) = ask(name, lang, Request::GetConfig).await {
                o.mode = cfg.network.mode;
                o.host = Some(cfg.network.host_address);
                o.reservations = cfg.network.dhcp.reservations.clone();
                o.nas_enabled = cfg.nas.enabled;
                o.ups_enabled = cfg.ups.enabled;
                o.rules = cfg.forward.rules.len();
            }
            if let Ok(Response::Dhcp(d)) = ask(name, lang, Request::DhcpStatus).await {
                o.dhcp = Some(d);
            }
            if let Ok(Response::Nas(n)) = ask(name, lang, Request::NasStatus).await {
                o.nas = Some(*n);
            }
            if let Ok(Response::Ups(u)) = ask(name, lang, Request::UpsStatus).await {
                o.ups = Some(*u);
            }
            if let Ok(Response::UpsHistory { samples, .. }) =
                ask(name, lang, Request::UpsHistory { hours: 24, max: 300 }).await
            {
                o.ups_history = samples;
            }
            if let Ok(Response::Forward(f)) = ask(name, lang, Request::ForwardStatus).await {
                o.forward = Some(f);
            }
            if let Ok(Response::Smtp(s)) = ask(name, lang, Request::SmtpStatus).await {
                o.smtp = Some(s);
            }
            if let Ok(Response::Syslog(s)) = ask(name, lang, Request::SyslogStatus).await {
                o.syslog = Some(s);
            }
            if let Ok(Response::Snmp(s)) = ask(name, lang, Request::SnmpStatus).await {
                o.snmp = Some(s);
            }
            if let Ok(Response::Webhook(s)) = ask(name, lang, Request::WebhookStatus).await {
                o.webhook = Some(s);
            }
            publish(UiEvent::Overview(Box::new(o)));
        }
        UiCommand::LoadGuard => {
            let r: Result<(AppConfig, nlm_core::guard::GuardStatus), String> = async {
                let Response::Config(cfg) = ask(name, lang, Request::GetConfig).await? else {
                    return Err("unexpected answer".into());
                };
                let Response::Guard(st) = ask(name, lang, Request::GuardStatus).await? else {
                    return Err("unexpected answer".into());
                };
                Ok((cfg, *st))
            }
            .await;
            match r {
                Ok(v) => publish(UiEvent::Guard(Box::new(v))),
                Err(e) => publish(UiEvent::Error(e)),
            }
        }
        UiCommand::LoadNas => {
            let r: Result<NasView, String> = async {
                let Response::Config(cfg) = ask(name, lang, Request::GetConfig).await? else {
                    return Err("unexpected answer".into());
                };
                let Response::Nas(status) = ask(name, lang, Request::NasStatus).await? else {
                    return Err("unexpected answer".into());
                };
                Ok(NasView {
                    config: cfg.nas,
                    status: *status,
                    reservations: cfg.network.dhcp.reservations,
                })
            }
            .await;
            match r {
                Ok(v) => publish(UiEvent::Nas(Box::new(v))),
                Err(e) => publish(UiEvent::Error(e)),
            }
        }
        UiCommand::NasTest {
            url,
            username,
            password,
            verify_tls,
        } => {
            let r = ask(
                name,
                lang,
                Request::NasTest {
                    url,
                    username,
                    password,
                    verify_tls,
                },
            )
            .await
            .and_then(|r| match r {
                Response::Nas(st) => Ok(st),
                other => Err(format!("{other:?}")),
            });
            publish(UiEvent::NasTested(r));
        }
        UiCommand::LoadUpdates => match ask(name, lang, Request::GetConfig).await {
            Ok(Response::Config(cfg)) => publish(UiEvent::Updates(cfg.updates)),
            Ok(_) => {}
            Err(e) => publish(UiEvent::Error(e)),
        },
        UiCommand::CheckUpdate => {
            let r = ask(name, lang, Request::UpdateCheck).await.and_then(|r| match r {
                Response::Update(i) => Ok(i),
                other => Err(format!("{other:?}")),
            });
            publish(UiEvent::UpdateChecked(r));
        }
        UiCommand::InstallUpdate => {
            let r = match ask(name, lang, Request::UpdateDownload).await {
                Ok(Response::UpdateReady(path)) => tokio::task::spawn_blocking(move || start_installer(&path, lang))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string())),
                Ok(other) => Err(format!("{other:?}")),
                Err(e) => Err(e),
            };
            publish(UiEvent::UpdateInstalled(r));
        }
        _ => {}
    }
}

/// Opens an http(s) page in the default browser.
fn open_url(url: &str) {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (op, file) = (HSTRING::from("open"), HSTRING::from(url));
    // SAFETY: the strings outlive the call.
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Starts the verified installer through UAC (it closes this program while updating).
fn start_installer(path: &str, lang: Lang) -> Result<String, String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let p = std::path::Path::new(path);
    if !p.is_file() || p.extension().and_then(|e| e.to_str()) != Some("exe") {
        return Err(format!("{path}: not an installer"));
    }
    // Only from the service's download folder (administrators and the service only), never
    // a path somebody else named (docs/security-review.zh-TW.md F2).
    let allowed = known_program_data()
        .map(|d| d.join("NasLanManager").join("updates"))
        .and_then(|d| d.canonicalize().ok());
    let inside = match (allowed, p.canonicalize()) {
        (Some(dir), Ok(file)) => file.parent() == Some(dir.as_path()),
        _ => false,
    };
    if !inside && !dev() {
        return Err(format!("{path}: not in the update folder"));
    }
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(path);
    // Same as CBXShell: an in-place update that waits for this control center to exit.
    let args = HSTRING::from(format!("--update --wait-pid {}", std::process::id()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => Ok(path.to_string()),
        Err(e) if e.code().0 as u32 == 0x8007_04C7 => Err(tr(
            lang,
            "已取消（未允許系統管理員權限）",
            "Cancelled (no administrator rights)",
        )
        .into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Forwarding configuration and counts for the forwarding page.
async fn load_forward(name: &str, lang: Lang) {
    let r: Result<ForwardView, String> = async {
        let pipe = pipe::connect(name)
            .await
            .map_err(|_| tr(lang, "無法連線到服務", "Cannot reach the service").to_string())?;
        let mut c = Client::new(pipe);
        let config = match c.call(Request::GetConfig).await.map_err(|e| e.to_string())? {
            Response::Config(c) => c,
            other => return Err(format!("{other:?}")),
        };
        let status = match c.call(Request::ForwardStatus).await.map_err(|e| e.to_string())? {
            Response::Forward(s) => s,
            other => return Err(format!("{other:?}")),
        };
        let mut receivers = crate::bridge::Receivers::default();
        if let Ok(Response::Smtp(x)) = c.call(Request::SmtpStatus).await {
            receivers.smtp = Some(x);
        }
        if let Ok(Response::Syslog(x)) = c.call(Request::SyslogStatus).await {
            receivers.syslog = Some(x);
        }
        if let Ok(Response::Snmp(x)) = c.call(Request::SnmpStatus).await {
            receivers.snmp = Some(x);
        }
        if let Ok(Response::Webhook(x)) = c.call(Request::WebhookStatus).await {
            receivers.webhook = Some(x);
        }
        Ok(ForwardView {
            config: config.forward,
            status,
            receivers,
        })
    }
    .await;
    match r {
        Ok(v) => publish(UiEvent::Forward(Box::new(v))),
        Err(e) => publish(UiEvent::Error(e)),
    }
}

/// Receiver settings and state for the settings page.
async fn load_receivers(name: &str, lang: Lang) {
    let r: Result<ReceiversView, String> = async {
        let pipe = pipe::connect(name)
            .await
            .map_err(|_| tr(lang, "無法連線到服務", "Cannot reach the service").to_string())?;
        let mut c = Client::new(pipe);
        let config = match c.call(Request::GetConfig).await.map_err(|e| e.to_string())? {
            Response::Config(c) => c,
            other => return Err(format!("{other:?}")),
        };
        let smtp_status = match c.call(Request::SmtpStatus).await.map_err(|e| e.to_string())? {
            Response::Smtp(s) => s,
            other => return Err(format!("{other:?}")),
        };
        let syslog_status = match c.call(Request::SyslogStatus).await.map_err(|e| e.to_string())? {
            Response::Syslog(s) => s,
            other => return Err(format!("{other:?}")),
        };
        let snmp_status = match c.call(Request::SnmpStatus).await.map_err(|e| e.to_string())? {
            Response::Snmp(s) => s,
            other => return Err(format!("{other:?}")),
        };
        let webhook_status = match c.call(Request::WebhookStatus).await.map_err(|e| e.to_string())? {
            Response::Webhook(s) => s,
            other => return Err(format!("{other:?}")),
        };
        Ok(ReceiversView {
            smtp: config.smtp,
            syslog: config.syslog,
            snmp: config.snmp,
            webhook: config.webhook,
            senders: config.senders,
            tls: config.tls,
            reservations: config.network.dhcp.reservations,
            mode: config.network.mode,
            host: config.network.host_address,
            smtp_status,
            syslog_status,
            snmp_status,
            webhook_status,
        })
    }
    .await;
    match r {
        Ok(v) => publish(UiEvent::Receivers(Box::new(v))),
        Err(e) => publish(UiEvent::Error(e)),
    }
}

/// Configuration, report, journal and DHCP state for the direct-link page.
async fn load_network(name: &str, lang: Lang) {
    let r: Result<NetView, String> = async {
        let pipe = pipe::connect(name)
            .await
            .map_err(|_| tr(lang, "無法連線到服務", "Cannot reach the service").to_string())?;
        let mut c = Client::new(pipe);
        let mut call = async |req: Request| c.call(req).await.map_err(|e| e.to_string());
        let config = match call(Request::GetConfig).await? {
            Response::Config(c) => c,
            other => return Err(format!("{other:?}")),
        };
        let report = match call(Request::NetworkReport).await? {
            Response::NetReport(r) => r,
            other => return Err(format!("{other:?}")),
        };
        let journal = match call(Request::NetworkJournal).await? {
            Response::Journal(j) => j,
            other => return Err(format!("{other:?}")),
        };
        let dhcp = match call(Request::DhcpStatus).await? {
            Response::Dhcp(d) => d,
            other => return Err(format!("{other:?}")),
        };
        Ok(NetView {
            config,
            report,
            journal,
            dhcp,
        })
    }
    .await;
    match r {
        Ok(v) => publish(UiEvent::Network(Box::new(v))),
        Err(e) => publish(UiEvent::Error(e)),
    }
}

/// Saves and applies `cfg` through `nlm-cli network apply-config`, started elevated (UAC).
/// The control center itself runs without administrator rights; the CLI next to it does the
/// privileged part and writes its outcome to a file we read back.
fn apply_elevated(
    cfg: &AppConfig,
    secrets: crate::bridge::Secrets,
    dev: bool,
    lang: Lang,
) -> Result<Vec<String>, String> {
    let cfg_path = temp_path("json");
    let mut value = serde_json::to_value(cfg).map_err(|e| e.to_string())?;
    // The passwords travel next to the configuration (the CLI stores it encrypted); the file is
    // in the user's own temp folder and removed right after.
    let mut secrets = secrets;
    let forward = std::mem::take(&mut secrets.forward);
    if let Some(obj) = value.as_object_mut() {
        if !forward.is_empty() {
            let map: serde_json::Map<String, serde_json::Value> = forward
                .into_iter()
                .map(|(k, v)| (k, v.map_or(serde_json::Value::Null, serde_json::Value::String)))
                .collect();
            obj.insert("forward_secrets".into(), serde_json::Value::Object(map));
        }
        for (k, p) in secrets.fields() {
            obj.insert(k.into(), p.map_or(serde_json::Value::Null, serde_json::Value::String));
        }
    }
    let json = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        // A new file only: nothing planted at this name is followed.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&cfg_path)
            .map_err(|e| format!("{}: {e}", cfg_path.display()))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("{}: {e}", cfg_path.display()))?;
    }
    // The elevated nlm-cli applies these bytes only (M2).
    let digest = nlm_core::update_core::hex(&nlm_core::update_core::sha256(json.as_bytes()));
    let r = run_elevated(dev, lang, |res| {
        format!(
            "network apply-config \"{}\" --sha256 {digest} --result \"{}\"",
            cfg_path.display(),
            res.display()
        )
    });
    let _ = std::fs::remove_file(&cfg_path);
    r
}

fn temp_path(ext: &str) -> std::path::PathBuf {
    let id = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    std::env::temp_dir().join(format!("nlm-apply-{id}.{ext}"))
}

/// `%ProgramData%` from the known-folder API, not the (user-changeable) environment (L6).
fn known_program_data() -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is copied, then freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const std::ffi::c_void));
        s.map(std::path::PathBuf::from)
    }
}

/// Runs `nlm-cli <args>` elevated (UAC) and reads its `--result` file: first line "ok" or
/// "error", then the lines to show.
fn run_elevated(dev: bool, lang: Lang, args: impl FnOnce(&std::path::Path) -> String) -> Result<Vec<String>, String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("nlm-cli.exe");
    if !exe.is_file() {
        return Err(format!("{} not found", exe.display()));
    }
    let res_path = temp_path("txt");
    let params = format!("{}{}", if dev { "--dev " } else { "" }, args(&res_path));
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(exe.as_os_str());
    let args = HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; the process handle is closed below.
    let started = unsafe { ShellExecuteExW(&mut info) };
    let outcome = match started {
        // ERROR_CANCELLED: the UAC prompt was declined.
        Err(e) if e.code().0 as u32 == 0x8007_04C7 => Err(tr(
            lang,
            "已取消（未允許系統管理員權限）",
            "Cancelled (no administrator rights)",
        )
        .into()),
        Err(e) => Err(e.to_string()),
        Ok(()) => {
            let mut code = 0u32;
            // SAFETY: valid process handle from ShellExecuteExW.
            unsafe {
                let _ = WaitForSingleObject(info.hProcess, INFINITE);
                let _ = GetExitCodeProcess(info.hProcess, &mut code);
                let _ = CloseHandle(info.hProcess);
            }
            let text = std::fs::read_to_string(&res_path).unwrap_or_default();
            let mut lines = text.lines();
            match lines.next() {
                Some("ok") => Ok(lines.filter(|l| *l != "no change needed").map(str::to_string).collect()),
                Some("error") => Err(lines.collect::<Vec<_>>().join(" ")),
                _ => Err(format!("nlm-cli exited with code {code}")),
            }
        }
    };
    let _ = std::fs::remove_file(&res_path);
    outcome
}
