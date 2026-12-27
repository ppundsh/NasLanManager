//! Connection to the service: keeps a subscription open (reconnecting every 5 s), shows
//! toasts, publishes the status and data for the UI, and executes UI commands.

use crate::bridge::{
    Asked, ForwardView, NasView, NetView, Operation, Origin, OverviewData, ReceiversView, UiCommand, UiEvent, UpsView,
};
use crate::text::{tr, Lang};
use crate::{handoff, toast, tray};
use nlm_core::config::AppConfig;
use nlm_core::notification::{Counts, Query};
use nlm_ipc::{pipe, Client, Event, IpcError, Request, Response, PROTOCOL_VERSION};
use std::future::Future;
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
    let changed = {
        let mut cur = STATUS.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::replace(&mut *cur, s) != s
    };
    // A retry that fails again changes nothing: no tray update.
    if changed {
        tray::post_status_changed();
    }
}

/// Commands of the countdown reminder's buttons: a queue of their own, so that they never
/// wait behind another command (a UAC prompt can hold the main queue for minutes).
static COUNTDOWN: OnceLock<UnboundedSender<crate::countdown::Command>> = OnceLock::new();

/// How long a countdown command may take (the service waits up to 5 s for the action to
/// start); after that the reminder's buttons work again.
const COUNTDOWN_REPLY: Duration = Duration::from_secs(15);

/// Sends a button's command of the countdown reminder to the service (any thread); the
/// answer goes to [`crate::countdown::host::reply`]. Without a link to hand it to, the
/// answer is given here: the window never waits for one that cannot come.
pub fn send_countdown(command: crate::countdown::Command) {
    if let Err(failure) = queue_countdown(COUNTDOWN.get(), command) {
        crate::countdown::host::reply(command.id, Err(failure));
    }
}

/// Hands `command` to the link's queue; fails when there is none or its reader is gone.
fn queue_countdown(
    tx: Option<&UnboundedSender<crate::countdown::Command>>,
    command: crate::countdown::Command,
) -> Result<(), crate::countdown::Failure> {
    tx.and_then(|tx| tx.send(command).ok())
        .ok_or(crate::countdown::Failure::Unreachable)
}

/// What the reminder is told: `None` = no answer in time, `Err` = the service was not reached.
fn countdown_outcome(answer: Option<Result<Response, String>>) -> Result<(), crate::countdown::Failure> {
    use crate::countdown::Failure;
    match answer {
        None => Err(Failure::NoReply),
        Some(Err(_)) => Err(Failure::Unreachable),
        Some(Ok(Response::Error { message, .. })) => Err(Failure::from_service(&message)),
        Some(Ok(_)) => Ok(()),
    }
}

async fn countdown_commands(name: String, mut rx: UnboundedReceiver<crate::countdown::Command>) {
    use crate::countdown::Kind;
    while let Some(command) = rx.recv().await {
        let name = name.clone();
        tokio::spawn(async move {
            let request = match command.kind {
                Kind::Cancel => Request::CancelShutdown,
                Kind::Now => Request::ShutdownNow,
            };
            let answer = tokio::time::timeout(COUNTDOWN_REPLY, ask_raw(&name, request))
                .await
                .ok();
            crate::countdown::host::reply(command.id, countdown_outcome(answer));
        });
    }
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
    let open = crate::center::is_open();
    queue_event(&mut EVENTS.lock().unwrap_or_else(|p| p.into_inner()), ev, open);
    tray::post_status_changed();
}

/// Queues `ev` for the control center. With the window closed nothing is kept (opening it
/// starts from fresh data and discards the queue); while open only the newest list and
/// status of each kind matter.
fn queue_event(q: &mut Vec<UiEvent>, ev: UiEvent, window_open: bool) {
    if !window_open {
        return;
    }
    let kind = |e: &UiEvent| -> Option<u8> {
        Some(match e {
            UiEvent::Inbox(_) => 0,
            UiEvent::Dhcp(_) => 1,
            UiEvent::SmtpStatus(_) => 2,
            UiEvent::SyslogStatus(_) => 3,
            UiEvent::SnmpStatus(_) => 4,
            UiEvent::NtpStatus(_) => 5,
            UiEvent::UpsStatus(_) => 6,
            UiEvent::NasStatus(_) => 7,
            UiEvent::ForwardStatus(_) => 8,
            UiEvent::WebhookStatus(_) => 9,
            _ => return None,
        })
    };
    if let Some(k) = kind(&ev) {
        q.retain(|e| kind(e) != Some(k));
    }
    q.push(ev);
}

pub fn start(dev: bool) {
    let (tx, rx) = unbounded_channel();
    let _ = SENDER.set(tx);
    let _ = DEV.set(dev);
    let (countdown_tx, countdown_rx) = unbounded_channel();
    let _ = COUNTDOWN.set(countdown_tx);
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
        rt.block_on(run(pipe::pipe_name(dev), lang, rx, countdown_rx));
    });
}

async fn run(
    name: String,
    lang: Lang,
    rx: UnboundedReceiver<Command>,
    countdown_rx: UnboundedReceiver<crate::countdown::Command>,
) {
    tokio::spawn(commands(name.clone(), lang, rx));
    tokio::spawn(countdown_commands(name.clone(), countdown_rx));
    let mut wait = FIRST_RETRY;
    loop {
        let mut connected = false;
        if let Err(e) = subscription(&name, lang, &mut connected).await {
            eprintln!("service link: {e}");
        }
        set_status(DISCONNECTED);
        // Without the service nobody knows whether it still counts: the reminder goes, and
        // comes back with the first status after reconnecting if it does.
        crate::countdown::host::publish(None);
        let had = std::mem::take(&mut *DEVICES.lock().unwrap_or_else(|p| p.into_inner()));
        if had.0.is_some() || had.1.is_some() {
            tray::post_jump_list();
        }
        wait = if connected { FIRST_RETRY } else { next_backoff(wait) };
        tokio::time::sleep(wait).await;
    }
}

/// Retry delay after the connection to the service is lost; it doubles while the service
/// stays unreachable, up to [`LAST_RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(60);

fn next_backoff(d: Duration) -> Duration {
    (d * 2).min(LAST_RETRY)
}

async fn subscription(name: &str, lang: Lang, connected: &mut bool) -> Result<(), IpcError> {
    let mut c = Client::new(pipe::connect(name).await?);
    *connected = true;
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
    // Counting down already (the manager started late, or reconnected): show the reminder.
    crate::countdown::host::publish(ups.as_ref());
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
            Event::Ntp(st) => publish(UiEvent::NtpStatus(st)),
            Event::Forward(st) => publish(UiEvent::ForwardStatus(st)),
            Event::Ups(st) => {
                // Not through `publish`: the reminder shows without the control center.
                crate::countdown::host::publish(Some(&st));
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
    /// The notification center's command this carries out.
    inbox: Option<UiCommand>,
    /// The kind a failure is reported as.
    asked: Asked,
}

impl Plan {
    /// Whether this needs a connection: a reload only lists the inbox, which nobody shows
    /// while the control center is closed.
    fn needs_service(&self, inbox_open: bool) -> bool {
        self.request.is_some() || self.retention || (self.reload && inbox_open)
    }
}

fn plan(cmd: Command, query: &mut Option<Query>) -> Plan {
    // A request of the notification center: answered to it by name.
    let inbox = match &cmd {
        Command::Ui(
            c @ (UiCommand::Load(_)
            | UiCommand::Open(_)
            | UiCommand::SetRead(..)
            | UiCommand::SetPinned(..)
            | UiCommand::Archive(_)
            | UiCommand::Unarchive(_)
            | UiCommand::Delete(_)
            | UiCommand::ArchiveMatching(_)
            | UiCommand::DeleteMatching(_)
            | UiCommand::MarkAllRead),
        ) => Some(c.clone()),
        _ => None,
    };
    let ui = |request: Request| Plan {
        request: Some(request),
        reload: true,
        from_ui: true,
        ..Default::default()
    };
    let plan = match cmd {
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
            // Changes nothing, so no list after it.
            UiCommand::Open(id) => Plan {
                reload: false,
                ..ui(Request::Get { id })
            },
            UiCommand::SetRead(ids, read) => ui(Request::SetRead { ids, read }),
            UiCommand::SetPinned(ids, pinned) => ui(Request::SetPinned { ids, pinned }),
            UiCommand::Archive(ids) => ui(Request::Archive { ids }),
            UiCommand::Unarchive(ids) => ui(Request::Unarchive { ids }),
            UiCommand::Delete(ids) => ui(Request::Delete { ids }),
            UiCommand::ArchiveMatching(q) => ui(Request::ArchiveMatching(q)),
            UiCommand::DeleteMatching(q) => ui(Request::DeleteMatching(q)),
            UiCommand::MarkAllRead => ui(Request::MarkAllRead),
            UiCommand::ApplyRetention => Plan {
                asked: Asked::Retention,
                ..ui(Request::ApplyRetention)
            },
            // Handled before planning (several requests / an elevated helper).
            UiCommand::LoadNetwork
            | UiCommand::ApplyConfig(..)
            | UiCommand::LoadReceivers
            | UiCommand::RenewCertificate
            | UiCommand::LoadForward
            | UiCommand::Operate(..)
            | UiCommand::TestChannel(..)
            | UiCommand::LoadUps(_)
            | UiCommand::LoadUpsRange(..)
            | UiCommand::LoadOverview
            | UiCommand::OpenUrl(_)
            | UiCommand::UpsTest { .. }
            | UiCommand::UpsScan(_)
            | UiCommand::UpsCommands
            | UiCommand::UpsRun(_)
            | UiCommand::ResetUpsCalibration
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
            UiCommand::LoadRetention => Plan {
                retention: true,
                from_ui: true,
                asked: Asked::Retention,
                ..Default::default()
            },
            // Read back what the service stored (it clamps values).
            UiCommand::SetRetention(p) => Plan {
                request: Some(Request::SetRetention(p)),
                retention: true,
                from_ui: true,
                asked: Asked::Retention,
                ..Default::default()
            },
        },
    };
    Plan { inbox, ..plan }
}

/// Why a read failed when the service answered with something else (another version of it).
fn unexpected(lang: Lang) -> String {
    tr(lang, "服務的回應不正確", "The service gave an unexpected answer").into()
}

/// The answer when a command could not reach the service.
fn unreachable(p: &Plan, why: String) -> Option<UiEvent> {
    match &p.inbox {
        Some(c) => Some(UiEvent::InboxAnswered(Box::new(c.clone()), Err(why))),
        None => p.from_ui.then_some(UiEvent::Error(p.asked, why)),
    }
}

/// What the answer to a command's request tells the UI.
fn requested(p: &Plan, answer: &Result<Response, IpcError>) -> Option<UiEvent> {
    match (&p.inbox, answer) {
        (Some(UiCommand::Open(_)), Ok(Response::Notification(Some(n)))) => {
            Some(UiEvent::InboxOpened(Box::new(n.clone())))
        }
        (Some(c), r) => {
            let r = r.as_ref().map(|_| ()).map_err(|e| e.to_string());
            Some(UiEvent::InboxAnswered(Box::new(c.clone()), r))
        }
        (None, Ok(Response::Retention(r))) => Some(UiEvent::RetentionApplied(*r)),
        (None, Ok(_)) => None,
        (None, Err(e)) => Some(UiEvent::Error(p.asked, e.to_string())),
    }
}

/// What listing the inbox tells the UI: the list, and the answer to a `Load`. A list that
/// fails is reported when the notification center asked for it (`failed`: its request has
/// been reported already); one after a push of the service is not.
fn listed(p: &Plan, q: &Query, failed: bool, lang: Lang, answer: Result<Response, IpcError>) -> Vec<UiEvent> {
    let about_list = |r| UiEvent::InboxAnswered(Box::new(UiCommand::Load(q.clone())), r);
    let why = match answer {
        Ok(Response::Notifications(items)) => {
            let mut v = vec![UiEvent::Inbox(items)];
            if matches!(p.inbox, Some(UiCommand::Load(_))) {
                v.push(about_list(Ok(())));
            }
            return v;
        }
        Ok(_) => unexpected(lang),
        Err(e) => e.to_string(),
    };
    if p.inbox.is_some() && !failed {
        vec![about_list(Err(why))]
    } else {
        Vec::new()
    }
}

/// The commands in the order they were sent.
struct Commands {
    rx: UnboundedReceiver<Command>,
    /// Taken out while looking for reloads: the next one to handle.
    held: Option<Command>,
}

impl Commands {
    /// The next command: the one held, or else waits for one. `None` once the queue is closed
    /// and nothing is left.
    async fn next(&mut self) -> Option<Command> {
        match self.held.take() {
            Some(cmd) => Some(cmd),
            None => self.rx.recv().await,
        }
    }

    /// Takes out the reloads that come next, up to any other command (kept for
    /// [`Commands::next`]). Whether there were any.
    fn take_reloads(&mut self) -> bool {
        let mut any = false;
        while self.held.is_none() {
            match self.rx.try_recv() {
                Ok(Command::Reload) => any = true,
                Ok(other) => self.held = Some(other),
                Err(_) => break,
            }
        }
        any
    }
}

/// Executes commands on short-lived connections (never competing with the event stream) and
/// publishes the results for the control center.
async fn commands(name: String, lang: Lang, rx: UnboundedReceiver<Command>) {
    let mut queue = Commands { rx, held: None };
    let mut query: Option<Query> = None;
    while let Some(cmd) = queue.next().await {
        let cmd = match cmd {
            Command::Ui(UiCommand::LoadNetwork) => {
                load_network(&name, lang).await;
                continue;
            }
            Command::Ui(UiCommand::ApplyConfig(origin, change)) => {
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
                // Answered on every path (no configuration, UAC declined, the helper failed):
                // the pages wait for this and take no `UiEvent::Error` for a save.
                publish(UiEvent::NetworkApplied(origin, r));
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
            Command::Ui(UiCommand::ResetUpsCalibration) => {
                let dev = DEV.get().copied().unwrap_or(false);
                let r = tokio::task::spawn_blocking(move || {
                    run_elevated(dev, lang, |res| {
                        format!("ups calibration reset --result \"{}\"", res.display())
                    })
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                publish(UiEvent::UpsCalibrationReset(r));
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
            Command::Ui(UiCommand::Operate(origin, op)) => {
                operate(origin, op, |req| ask(&name, lang, req), publish).await;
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
        p.reload |= queue.take_reloads();
        if !p.needs_service(query.is_some()) {
            continue;
        }
        let service = pipe::connect(&name).await.ok().map(Client::new);
        carry_out(p, query.as_ref(), lang, service, publish).await;
    }
}

/// The service as [`carry_out`] needs it (the tests answer in its place).
trait Service {
    fn call(&mut self, req: Request) -> impl Future<Output = Result<Response, IpcError>> + Send;
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Service for Client<S> {
    fn call(&mut self, req: Request) -> impl Future<Output = Result<Response, IpcError>> + Send {
        Client::call(self, req)
    }
}

/// Carries out a planned command (`service` is `None` when it cannot be reached): its
/// request, whose answer is told first, then what is read after it.
async fn carry_out(
    mut p: Plan,
    query: Option<&Query>,
    lang: Lang,
    service: Option<impl Service>,
    mut publish: impl FnMut(UiEvent),
) {
    let Some(mut service) = service else {
        let why = tr(lang, "無法連線到服務", "Cannot reach the service").into();
        if let Some(ev) = unreachable(&p, why) {
            publish(ev);
        }
        return;
    };
    let mut failed = false;
    if let Some(req) = p.request.take() {
        let r = service.call(req).await;
        failed = r.is_err();
        if let Some(ev) = requested(&p, &r) {
            publish(ev);
        }
    }
    if p.retention {
        match service.call(Request::GetConfig).await {
            Ok(Response::Config(cfg)) => publish(UiEvent::Retention(cfg.retention)),
            Ok(_) => {}
            Err(e) => publish(UiEvent::Error(p.asked, e.to_string())),
        }
    }
    if let (true, Some(q)) = (p.reload, query) {
        let r = service.call(Request::List(q.clone())).await;
        if let Err(e) = &r {
            eprintln!("list failed: {e}");
        }
        listed(&p, q, failed, lang, r).into_iter().for_each(publish);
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

/// The request behind a page's operation.
fn operation(op: Operation) -> Request {
    match op {
        Operation::CancelShutdown => Request::CancelShutdown,
        Operation::RefreshNas => Request::NasRefresh,
        Operation::RetryDeliveries => Request::RetryDeliveries(None),
    }
}

/// Asks for an operation and tells the page how it ended.
async fn operate<A: Future<Output = Result<Response, String>>>(
    origin: Origin,
    op: Operation,
    ask: impl FnOnce(Request) -> A,
    mut publish: impl FnMut(UiEvent),
) {
    publish(operated(origin, ask(operation(op)).await));
}

/// How an operation ended, for the page that asked: any answer but a refusal is a success.
fn operated(origin: Origin, answer: Result<Response, String>) -> UiEvent {
    UiEvent::Operated(origin, answer.map(|_| ()))
}

/// What a history request answered, for the charts. A failure has an event of its own: it
/// concerns the charts only, never the settings read next to it.
fn history_event(answer: Result<Response, String>) -> UiEvent {
    match answer {
        Ok(Response::UpsHistory { samples, stats }) => UiEvent::UpsHistory(samples, stats),
        Ok(_) => UiEvent::UpsHistoryFailed("unexpected answer".into()),
        Err(e) => UiEvent::UpsHistoryFailed(e),
    }
}

/// What `LoadUps` tells the UPS pages: the settings with the state, and the history, each
/// with its own outcome (a history that cannot be read must not keep the settings back).
fn ups_loaded(settings: Result<UpsView, String>, history: Result<Response, String>) -> [UiEvent; 2] {
    [
        match settings {
            Ok(v) => UiEvent::Ups(Box::new(v)),
            Err(e) => UiEvent::Error(Asked::Ups, e),
        },
        history_event(history),
    ]
}

/// UPS, NAS and update commands.
async fn device(c: UiCommand, name: &str, lang: Lang) {
    match c {
        UiCommand::LoadUps(hours) => {
            let settings: Result<UpsView, String> = async {
                let Response::Config(cfg) = ask(name, lang, Request::GetConfig).await? else {
                    return Err("unexpected answer".into());
                };
                let Response::Ups(status) = ask(name, lang, Request::UpsStatus).await? else {
                    return Err("unexpected answer".into());
                };
                Ok(UpsView {
                    config: cfg.ups,
                    status: *status,
                    host: cfg.network.host_address,
                    reservations: cfg.network.dhcp.reservations,
                })
            }
            .await;
            let history = ask(name, lang, Request::UpsHistory { hours, max: 600 }).await;
            // The live trend starts with the last hour already stored.
            if let Ok(Response::UpsHistory { samples, .. }) =
                ask(name, lang, Request::UpsHistory { hours: 1, max: 600 }).await
            {
                publish(UiEvent::UpsRecent(samples));
            }
            for ev in ups_loaded(settings, history) {
                publish(ev);
            }
        }
        UiCommand::LoadUpsRange(from, to) => publish(history_event(
            ask(name, lang, Request::UpsHistoryRange { from, to, max: 600 }).await,
        )),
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
                        // Refused here, before any UAC prompt, when the name is not plain.
                        ups_run_args(&cmd, pid, std::path::Path::new(""))?;
                        run_elevated(dev, lang, |res| ups_run_args(&cmd, pid, res).unwrap_or_default()).map(|_| ())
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
                    return Err(unexpected(lang));
                };
                let Response::Guard(st) = ask(name, lang, Request::GuardStatus).await? else {
                    return Err(unexpected(lang));
                };
                Ok((cfg, *st))
            }
            .await;
            match r {
                Ok(v) => publish(UiEvent::Guard(Box::new(v))),
                Err(e) => publish(UiEvent::Error(Asked::Guard, e)),
            }
        }
        UiCommand::LoadNas => {
            let r: Result<NasView, String> = async {
                let Response::Config(cfg) = ask(name, lang, Request::GetConfig).await? else {
                    return Err(unexpected(lang));
                };
                let Response::Nas(status) = ask(name, lang, Request::NasStatus).await? else {
                    return Err(unexpected(lang));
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
                Err(e) => publish(UiEvent::Error(Asked::Nas, e)),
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
            Ok(_) => publish(UiEvent::Error(Asked::Updates, unexpected(lang))),
            Err(e) => publish(UiEvent::Error(Asked::Updates, e)),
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
                Ok(Response::UpdateReady(path)) => {
                    tokio::task::spawn_blocking(move || start_installer(&path, dev(), lang))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                }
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
/// The installer sits in the service's folder, which only administrators can read, so the
/// shell cannot start it for this (unelevated) process: an elevated nlm-cli checks the path
/// and starts it instead.
fn start_installer(path: &str, dev: bool, lang: Lang) -> Result<String, String> {
    // The service's download folder; under `nlm-service --console`, its dev data folder.
    let base = if dev {
        std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("NasLanManager-dev"))
    } else {
        known_program_data().map(|d| d.join("NasLanManager"))
    };
    let dir = base
        .map(|d| d.join("updates"))
        .and_then(|d| d.to_str().map(str::to_string))
        .unwrap_or_default();
    let pid = std::process::id();
    update_install_args(path, &dir, pid, std::path::Path::new(""))?;
    run_elevated(dev, lang, |res| {
        update_install_args(path, &dir, pid, res).unwrap_or_default()
    })
    .map(|_| path.to_string())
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
            _ => return Err(unexpected(lang)),
        };
        let status = match c.call(Request::ForwardStatus).await.map_err(|e| e.to_string())? {
            Response::Forward(s) => s,
            _ => return Err(unexpected(lang)),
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
        Err(e) => publish(UiEvent::Error(Asked::Forward, e)),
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
        let ntp_status = match c.call(Request::NtpStatus).await.map_err(|e| e.to_string())? {
            Response::Ntp(s) => s,
            other => return Err(format!("{other:?}")),
        };
        Ok(ReceiversView {
            smtp: config.smtp,
            syslog: config.syslog,
            snmp: config.snmp,
            webhook: config.webhook,
            ntp: config.ntp,
            senders: config.senders,
            tls: config.tls,
            reservations: config.network.dhcp.reservations,
            mode: config.network.mode,
            host: config.network.host_address,
            smtp_status,
            syslog_status,
            snmp_status,
            webhook_status,
            ntp_status,
        })
    }
    .await;
    match r {
        Ok(v) => publish(UiEvent::Receivers(Box::new(v))),
        Err(e) => publish(UiEvent::Error(Asked::Receivers, e)),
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
        Err(e) => publish(UiEvent::Error(Asked::Network, e)),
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
    let mut value = serde_json::to_value(cfg).map_err(|e| e.to_string())?;
    // The passwords travel next to the configuration (the CLI stores them encrypted), in a file
    // only this user, SYSTEM and Administrators can open (see `handoff`).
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
    let file = handoff::SecretFile::create(&handoff::folder(dev, lang)?, json.as_bytes())?;
    // The elevated nlm-cli applies these bytes only (M2).
    let digest = nlm_core::update_core::hex(&nlm_core::update_core::sha256(json.as_bytes()));
    let r = run_elevated(dev, lang, |res| {
        format!(
            "network apply-config \"{}\" --sha256 {digest} --result \"{}\"",
            file.path().display(),
            res.display()
        )
    });
    // Closing it deletes it, on every path (also when this process ends).
    drop(file);
    r
}

/// `%ProgramData%` from the known-folder API, not the (user-changeable) environment (L6).
fn known_program_data() -> Option<std::path::PathBuf> {
    handoff::known_folder(&windows::Win32::UI::Shell::FOLDERID_ProgramData)
}

/// Waits for a process to end; its exit code, if that can be read. An error only when it may
/// still be running: there is no handle to wait on (ShellExecuteExW may succeed without
/// one) or the wait fails.
fn wait_for_exit(process: windows::Win32::Foundation::HANDLE) -> windows::core::Result<Option<u32>> {
    use windows::Win32::Foundation::{ERROR_INVALID_HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    if process.is_invalid() {
        return Err(ERROR_INVALID_HANDLE.to_hresult().into());
    }
    let mut code = 0u32;
    // SAFETY: plain Win32 calls with a handle of the caller and a valid out pointer.
    unsafe {
        if WaitForSingleObject(process, INFINITE) != WAIT_OBJECT_0 {
            return Err(windows::core::Error::from_thread());
        }
        Ok(GetExitCodeProcess(process, &mut code).is_ok().then_some(code))
    }
}

/// What the ended `nlm-cli` reported in its result file; the exit code is only for the
/// message when it reported nothing.
fn helper_outcome(text: &str, code: Option<u32>) -> Result<Vec<String>, String> {
    let mut lines = text.lines();
    match (lines.next(), code) {
        (Some("ok"), _) => Ok(lines.filter(|l| *l != "no change needed").map(str::to_string).collect()),
        (Some("error"), _) => Err(lines.collect::<Vec<_>>().join(" ")),
        (_, Some(code)) => Err(format!("nlm-cli exited with code {code}")),
        (_, None) => Err("nlm-cli exited without a result".into()),
    }
}

/// Runs `nlm-cli <args>` elevated (UAC) and reads its `--result` file: first line "ok" or
/// "error", then the lines to show.
fn run_elevated(dev: bool, lang: Lang, args: impl FnOnce(&std::path::Path) -> String) -> Result<Vec<String>, String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("nlm-cli.exe");
    if !exe.is_file() {
        return Err(format!("{} not found", exe.display()));
    }
    let res_path = handoff::new_path(&handoff::folder(dev, lang)?, "txt");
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
            let ended = wait_for_exit(info.hProcess);
            if !info.hProcess.is_invalid() {
                // SAFETY: the process handle from ShellExecuteExW, not used after this.
                let _ = unsafe { CloseHandle(info.hProcess) };
            }
            match ended {
                // It may still be running: its result file says nothing yet.
                Err(e) => Err(format!(
                    "{} ({e})",
                    tr(
                        lang,
                        "無法確認 nlm-cli 是否已完成，請確認目前的狀態後再試",
                        "Cannot tell whether nlm-cli has finished; check the current state before trying again",
                    )
                )),
                Ok(code) => helper_outcome(&std::fs::read_to_string(&res_path).unwrap_or_default(), code),
            }
        }
    };
    let _ = std::fs::remove_file(&res_path);
    outcome
}

/// The elevated command line for one UPS instant command. `cmd` comes from the NUT server
/// (LIST CMD), so anything but a plain command name is refused before it reaches a command
/// line (it could otherwise add its own --result / --grant arguments).
fn ups_run_args(cmd: &str, pid: u32, result: &std::path::Path) -> Result<String, String> {
    if !nlm_core::ups::is_command_name(cmd) {
        return Err(format!("invalid UPS command name {cmd:?}"));
    }
    Ok(format!("ups run {cmd} --grant {pid} --result \"{}\"", result.display()))
}

/// The elevated command line that starts a downloaded installer: `nlm-cli update install`
/// checks the path again (it can read the folder) and starts it. Only an installer directly
/// in the service's download folder.
fn update_install_args(path: &str, updates_dir: &str, pid: u32, result: &std::path::Path) -> Result<String, String> {
    if !nlm_core::update::is_update_installer(path, updates_dir) {
        return Err(format!("{path}: not in the update folder"));
    }
    Ok(format!(
        "update install \"{path}\" --wait-pid {pid} --result \"{}\"",
        result.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A helper that cannot be waited for is an error, not a finished one.
    #[test]
    fn waiting_for_the_elevated_helper() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        assert!(wait_for_exit(HANDLE::default()).is_err());
        assert!(wait_for_exit(INVALID_HANDLE_VALUE).is_err());
        // Not a handle of this process: the wait itself fails.
        assert!(wait_for_exit(HANDLE(0x7fff_fff0 as _)).is_err());
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit 7"])
            .spawn()
            .unwrap();
        // May be waited for but not queried: ended, without an exit code.
        // SAFETY: plain Win32 calls; the handle is closed.
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, false, child.id()).unwrap();
            let ended = wait_for_exit(h);
            CloseHandle(h).unwrap();
            assert_eq!(ended.unwrap(), None);
        }
        assert_eq!(wait_for_exit(HANDLE(child.as_raw_handle())).unwrap(), Some(7));
        child.wait().unwrap();
    }

    /// The result file decides, whatever is known of the exit code.
    #[test]
    fn the_result_file_decides_the_outcome() {
        for code in [None, Some(0), Some(1)] {
            assert_eq!(helper_outcome("ok\nno change needed", code), Ok(vec![]));
            assert_eq!(helper_outcome("ok\na\nb", code), Ok(vec!["a".into(), "b".into()]));
            assert_eq!(helper_outcome("error\nrefused", code), Err("refused".into()));
        }
        assert_eq!(helper_outcome("", Some(3)), Err("nlm-cli exited with code 3".into()));
        assert_eq!(helper_outcome("", None), Err("nlm-cli exited without a result".into()));
    }

    /// With only the tray icon (no inbox open), a reload from a count change needs no
    /// connection to the service.
    #[test]
    fn idle_reload_needs_no_connection() {
        let reload = Plan {
            reload: true,
            ..Default::default()
        };
        assert!(!reload.needs_service(false));
        assert!(reload.needs_service(true), "the inbox is open: list it");
        let ask = Plan {
            request: Some(Request::Counts),
            ..Default::default()
        };
        assert!(ask.needs_service(false));
        let retention = Plan {
            retention: true,
            ..Default::default()
        };
        assert!(retention.needs_service(false));
    }

    /// While the control center is closed nothing is kept for it (opening it discards the
    /// queue anyway); while open the newest of each status replaces the older one.
    #[test]
    fn events_are_queued_only_for_an_open_window() {
        let mut q = Vec::new();
        queue_event(&mut q, UiEvent::Error(Asked::Other, "x".into()), false);
        queue_event(&mut q, UiEvent::NtpStatus(Default::default()), false);
        assert!(q.is_empty());
        queue_event(&mut q, UiEvent::NtpStatus(Default::default()), true);
        queue_event(&mut q, UiEvent::NtpStatus(Default::default()), true);
        queue_event(&mut q, UiEvent::Error(Asked::Other, "x".into()), true);
        assert_eq!(q.len(), 2);
    }

    /// An error names the kind of request that failed, so that only the page that sends
    /// that kind shows it: the retention requests are the receivers page's, the list's are
    /// the inbox's, and what no page waits for is nobody's.
    #[test]
    fn errors_name_the_kind_of_request() {
        let asked = |c: UiCommand| plan(Command::Ui(c), &mut None).asked;
        let policy = nlm_core::config::RetentionPolicy::default;
        assert_eq!(asked(UiCommand::LoadRetention), Asked::Retention);
        assert_eq!(asked(UiCommand::SetRetention(policy())), Asked::Retention);
        assert_eq!(asked(UiCommand::ApplyRetention), Asked::Retention);
        assert_eq!(asked(UiCommand::CancelShutdown), Asked::Other);
        assert_eq!(plan(Command::MarkAllRead, &mut None).asked, Asked::Other);
        // A failed read of the UPS settings is the UPS pages'.
        assert_eq!(
            ups_loaded(Err("pipe".into()), Ok(ups_history()))[0],
            UiEvent::Error(Asked::Ups, "pipe".into())
        );
    }

    /// Every request of the notification center is answered to it by name, before the list
    /// that follows; the retention requests and the tray's are not its own.
    #[test]
    fn inbox_requests_are_answered_by_name() {
        let q = Query::default;
        let refused = || {
            Err(IpcError::Remote {
                code: nlm_ipc::protocol::ErrorCode::Internal,
                message: "pipe".into(),
            })
        };
        let err = |r: Result<Response, IpcError>| r.unwrap_err().to_string();
        let answered = |c: &UiCommand, r| UiEvent::InboxAnswered(Box::new(c.clone()), r);
        let changes = [
            UiCommand::SetRead(vec![1], true),
            UiCommand::SetPinned(vec![1], true),
            UiCommand::Archive(vec![1]),
            UiCommand::Unarchive(vec![1]),
            UiCommand::Delete(vec![1]),
            UiCommand::ArchiveMatching(q()),
            UiCommand::DeleteMatching(q()),
            UiCommand::MarkAllRead,
        ];
        let list = || Ok(Response::Notifications(Vec::new()));
        for c in &changes {
            let p = plan(Command::Ui(c.clone()), &mut None);
            assert!(p.request.is_some() && p.reload);
            assert_eq!(unreachable(&p, "no".into()), Some(answered(c, Err("no".into()))));
            assert_eq!(requested(&p, &refused()), Some(answered(c, Err(err(refused())))));
            assert_eq!(requested(&p, &Ok(Response::Ok)), Some(answered(c, Ok(()))));
            // The list after it: only data; its failure is a failed `Load`, said once.
            assert_eq!(listed(&p, &q(), false, Lang::En, list()), [UiEvent::Inbox(Vec::new())]);
            let load = UiCommand::Load(q());
            assert_eq!(
                listed(&p, &q(), false, Lang::En, refused()),
                [answered(&load, Err(err(refused())))]
            );
            assert_eq!(listed(&p, &q(), true, Lang::En, refused()), []);
        }
        let load = UiCommand::Load(q());
        let mut query = None;
        let p = plan(Command::Ui(load.clone()), &mut query);
        assert!(p.request.is_none() && query == Some(q()));
        assert_eq!(unreachable(&p, "no".into()), Some(answered(&load, Err("no".into()))));
        assert_eq!(
            listed(&p, &q(), false, Lang::En, list()),
            [UiEvent::Inbox(Vec::new()), answered(&load, Ok(()))]
        );
        assert_eq!(
            listed(&p, &q(), false, Lang::En, Ok(Response::Ok)),
            [answered(&load, Err("The service gave an unexpected answer".into()))]
        );
        // One notification whole: the notification itself, nothing listed after it.
        let open = UiCommand::Open(1);
        let p = plan(Command::Ui(open.clone()), &mut query);
        assert!(matches!(p.request, Some(Request::Get { id: 1 })) && !p.reload);
        let n = crate::inbox::tests::n(1, true);
        assert_eq!(
            requested(&p, &Ok(Response::Notification(Some(n.clone())))),
            Some(UiEvent::InboxOpened(Box::new(n)))
        );
        assert_eq!(
            requested(&p, &Ok(Response::Notification(None))),
            Some(answered(&open, Ok(())))
        );
        assert_eq!(requested(&p, &refused()), Some(answered(&open, Err(err(refused())))));
        assert_eq!(unreachable(&p, "no".into()), Some(answered(&open, Err("no".into()))));
        // Not the notification center's: a push, the tray, the retention run.
        for c in [Command::Reload, Command::MarkAllRead] {
            let p = plan(c, &mut None);
            assert_eq!(unreachable(&p, "no".into()), None);
            assert_eq!(listed(&p, &q(), false, Lang::En, refused()), []);
        }
        let p = plan(Command::Ui(UiCommand::ApplyRetention), &mut None);
        assert_eq!(
            requested(&p, &refused()),
            Some(UiEvent::Error(Asked::Retention, err(refused())))
        );
        assert_eq!(
            unreachable(&p, "no".into()),
            Some(UiEvent::Error(Asked::Retention, "no".into()))
        );
    }

    /// A service that gives these answers, one for each request it notes.
    struct Answers<'a>(std::vec::IntoIter<Result<Response, IpcError>>, &'a mut Vec<String>);

    impl Service for Answers<'_> {
        fn call(&mut self, req: Request) -> impl Future<Output = Result<Response, IpcError>> + Send {
            let name = format!("{req:?}").split(['(', ' ']).next().unwrap().to_string();
            self.1.push(name);
            std::future::ready(self.0.next().expect("an answer for each request"))
        }
    }

    /// A command as it is carried out: the requests in order, and what is told, in order.
    /// `answers` is `None` when the service cannot be reached.
    fn carried_out(c: UiCommand, answers: Option<Vec<Result<Response, IpcError>>>) -> (Vec<String>, Vec<UiEvent>) {
        let (mut asked, mut told) = (Vec::new(), Vec::new());
        let mut query = Some(Query::default());
        let p = plan(Command::Ui(c), &mut query);
        let service = answers.map(|a| Answers(a.into_iter(), &mut asked));
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(carry_out(p, query.as_ref(), Lang::En, service, |ev| told.push(ev)));
        (asked, told)
    }

    /// The whole of a request of the notification center: its answer is told, before the
    /// list; a list that fails after a failed request is not told over it.
    #[test]
    fn the_answer_is_told_before_the_list() {
        let refused = || {
            Err(IpcError::Remote {
                code: nlm_ipc::protocol::ErrorCode::Internal,
                message: "pipe".into(),
            })
        };
        let list = || Ok(Response::Notifications(Vec::new()));
        let why = || Err::<(), _>("service error (Internal): pipe".to_string());
        let answered = |c: &UiCommand, r| UiEvent::InboxAnswered(Box::new(c.clone()), r);
        let del = UiCommand::Delete(vec![1]);
        let load = UiCommand::Load(Query::default());
        let both = ["Delete", "List"].map(String::from).to_vec();
        for (answers, want) in [
            (
                vec![Ok(Response::Ok), list()],
                vec![answered(&del, Ok(())), UiEvent::Inbox(Vec::new())],
            ),
            (
                vec![refused(), list()],
                vec![answered(&del, why()), UiEvent::Inbox(Vec::new())],
            ),
            (vec![refused(), refused()], vec![answered(&del, why())]),
            (
                vec![Ok(Response::Ok), refused()],
                vec![answered(&del, Ok(())), answered(&load, why())],
            ),
        ] {
            assert_eq!(carried_out(del.clone(), Some(answers)), (both.clone(), want));
        }
        let none = || Err("Cannot reach the service".to_string());
        for c in [&del, &load] {
            assert_eq!(carried_out(c.clone(), None), (vec![], vec![answered(c, none())]));
        }
        assert_eq!(
            carried_out(load.clone(), Some(vec![list()])).1,
            [UiEvent::Inbox(Vec::new()), answered(&load, Ok(()))]
        );
    }

    /// A request in short: a list by the text of its query, which tells the queries apart.
    fn brief(req: &Request) -> String {
        match req {
            Request::List(q) => format!("List {}", q.text.as_deref().unwrap_or_default()),
            other => format!("{other:?}"),
        }
    }

    /// Runs the real command loop on `cmds`, all queued before it starts, until it has
    /// nothing left, against a pipe that answers in the service's place. Returns the requests
    /// of each connection in order, and apart from them the number of history requests:
    /// `LoadUpsRange` runs in a task of its own, in no particular order to the others.
    fn run_commands(label: &str, cmds: Vec<Command>) -> (Vec<Vec<String>>, usize) {
        use nlm_ipc::protocol::{ClientFrame, ServerFrame};
        use std::sync::Arc;
        use tokio::net::windows::named_pipe::ServerOptions;

        // `connect` takes a name with this ending without the service's account behind it.
        let name = format!(r"\\.\pipe\NasLanManager-test-{}-{label}-dev", std::process::id());
        let own_task = |c: &&Command| matches!(c, Command::Ui(UiCommand::LoadUpsRange(..)));
        let histories = cmds.iter().filter(own_task).count();
        let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let is_history = |c: &Vec<String>| c.iter().any(|r| r.starts_with("UpsHistoryRange"));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut instance = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
            let (served, server_name) = (asked.clone(), name.clone());
            tokio::spawn(async move {
                loop {
                    instance.connect().await.unwrap();
                    // The next instance exists before this one answers: the loop always finds one.
                    let next = ServerOptions::new().create(&server_name).unwrap();
                    let mut stream = std::mem::replace(&mut instance, next);
                    let served = served.clone();
                    tokio::spawn(async move {
                        let mut connection = None;
                        while let Ok(Some(f)) = nlm_ipc::read_frame::<_, ClientFrame>(&mut stream).await {
                            {
                                let mut all = served.lock().unwrap();
                                let i = *connection.get_or_insert_with(|| {
                                    all.push(Vec::new());
                                    all.len() - 1
                                });
                                all[i].push(brief(&f.body));
                            }
                            let body = match f.body {
                                Request::List(_) => Response::Notifications(Vec::new()),
                                _ => Response::Ok,
                            };
                            let reply = ServerFrame::Reply { id: f.id, body };
                            if nlm_ipc::write_frame(&mut stream, &reply).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            let (tx, rx) = unbounded_channel();
            cmds.into_iter().for_each(|c| tx.send(c).unwrap());
            drop(tx);
            commands(name.clone(), Lang::En, rx).await;
            // The tasks may outlive the loop. The limit only ends a run that has failed.
            let all_told = async {
                while asked.lock().unwrap().iter().filter(|c| is_history(c)).count() < histories {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(30), all_told).await;
        });
        let all = std::mem::take(&mut *asked.lock().unwrap());
        let (history, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(is_history);
        (rest, history.len())
    }

    fn load(text: &str) -> Command {
        Command::Ui(UiCommand::Load(Query {
            text: Some(text.into()),
            ..Default::default()
        }))
    }

    fn refresh_nas() -> Command {
        Command::Ui(UiCommand::Operate(Origin::Nas, Operation::RefreshNas))
    }

    fn history() -> Command {
        Command::Ui(UiCommand::LoadUpsRange(1, 2))
    }

    /// Commands that queued up (the loop was waiting for UAC) are carried out in the order
    /// they were sent, once each.
    #[test]
    fn queued_commands_keep_their_order() {
        let read = |read| Command::Ui(UiCommand::SetRead(vec![1], read));
        let pin = |pinned| Command::Ui(UiCommand::SetPinned(vec![1], pinned));
        let (asked, _) = run_commands(
            "order",
            vec![
                load("a"),
                read(true),
                read(false),
                load("b"),
                pin(true),
                pin(false),
                Command::CloseInbox,
                Command::MarkAllRead,
                Command::Reload,
                load("c"),
                read(true),
            ],
        );
        let set_read = |read| brief(&Request::SetRead { ids: vec![1], read });
        let set_pinned = |pinned| brief(&Request::SetPinned { ids: vec![1], pinned });
        let list = |text: &str| format!("List {text}");
        assert_eq!(
            asked,
            [
                vec![list("a")],
                vec![set_read(true), list("a")],
                vec![set_read(false), list("a")],
                vec![list("b")],
                vec![set_pinned(true), list("b")],
                vec![set_pinned(false), list("b")],
                // Closed: nothing to list.
                vec![brief(&Request::MarkAllRead)],
                vec![list("c")],
                vec![set_read(true), list("c")],
            ]
        );
    }

    /// Reloads right after a command become part of it (one connection, one list); one
    /// behind another command stays behind it.
    #[test]
    fn a_reload_joins_only_the_command_before_it() {
        let (asked, histories) = run_commands(
            "reload",
            vec![
                load("a"),
                Command::Reload,
                Command::Reload,
                Command::MarkAllRead,
                Command::Ui(UiCommand::CancelShutdown),
                Command::Reload,
                Command::Reload,
                Command::MarkAllRead,
                refresh_nas(),
                // Not part of the ones handled before planning: on its own.
                Command::Reload,
                history(),
                Command::Reload,
                Command::MarkAllRead,
            ],
        );
        let list = || "List a".to_string();
        let mark = || brief(&Request::MarkAllRead);
        assert_eq!(
            asked,
            [
                vec![list()],
                vec![mark()],
                vec![brief(&Request::CancelShutdown), list()],
                vec![mark()],
                vec![brief(&operation(Operation::RefreshNas))],
                vec![list()],
                vec![list()],
                vec![mark()],
            ]
        );
        assert_eq!(histories, 1);
    }

    /// A command taken out while looking for reloads is not lost when its turn, or the one
    /// before it, ends early: no service needed, handled before planning, or a task of its own.
    #[test]
    fn a_turn_that_ends_early_loses_nothing() {
        let (asked, histories) = run_commands(
            "early",
            vec![
                Command::CloseInbox,
                history(),
                Command::CloseInbox,
                Command::CloseInbox,
                refresh_nas(),
                Command::Reload,
                history(),
                Command::Reload,
                Command::MarkAllRead,
                refresh_nas(),
            ],
        );
        let refresh = || vec![brief(&operation(Operation::RefreshNas))];
        assert_eq!(asked, [refresh(), vec![brief(&Request::MarkAllRead)], refresh()]);
        assert_eq!(histories, 2);
    }

    /// A command held back is next without waiting for another to be sent, also once the
    /// queue is closed. With nothing to do the loop sleeps until something is sent.
    #[test]
    fn a_held_command_is_next_and_an_empty_queue_waits() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};

        struct Wakes(AtomicUsize);
        impl Wake for Wakes {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let wakes = Arc::new(Wakes(AtomicUsize::new(0)));
        let waker = Waker::from(wakes.clone());
        let mut cx = Context::from_waker(&waker);
        let woken = || wakes.0.load(Ordering::SeqCst);

        let (tx, rx) = unbounded_channel();
        let mut queue = Commands { rx, held: None };
        tx.send(Command::Reload).unwrap();
        tx.send(Command::CloseInbox).unwrap();
        tx.send(Command::Reload).unwrap();
        assert!(queue.take_reloads());
        assert!(!queue.take_reloads(), "not past the command held");
        {
            let mut next = std::pin::pin!(queue.next());
            assert!(matches!(
                next.as_mut().poll(&mut cx),
                Poll::Ready(Some(Command::CloseInbox))
            ));
        }
        assert!(queue.take_reloads());
        assert!(!queue.take_reloads(), "nothing queued");
        {
            let mut next = std::pin::pin!(queue.next());
            assert!(next.as_mut().poll(&mut cx).is_pending());
            assert_eq!(woken(), 0, "asleep, not polling again");
            tx.send(Command::MarkAllRead).unwrap();
            assert_eq!(woken(), 1);
            assert!(matches!(
                next.as_mut().poll(&mut cx),
                Poll::Ready(Some(Command::MarkAllRead))
            ));
        }
        tx.send(Command::CloseInbox).unwrap();
        drop(tx);
        assert!(!queue.take_reloads());
        for last in [true, false] {
            let mut next = std::pin::pin!(queue.next());
            let Poll::Ready(cmd) = next.as_mut().poll(&mut cx) else {
                panic!("a closed queue does not wait");
            };
            assert_eq!(matches!(cmd, Some(Command::CloseInbox)), last);
            assert_eq!(cmd.is_none(), !last);
        }
    }

    /// Asking for an operation tells its page the outcome, once.
    #[test]
    fn an_operation_tells_its_page() {
        for (answer, want) in [
            (Ok(Response::Ok), Ok(())),
            (Err("pipe".to_string()), Err("pipe".to_string())),
        ] {
            let mut told = Vec::new();
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(operate(
                    Origin::Nas,
                    Operation::RefreshNas,
                    |req| {
                        assert!(matches!(req, Request::NasRefresh));
                        std::future::ready(answer)
                    },
                    |ev| told.push(ev),
                ));
            assert_eq!(told, [UiEvent::Operated(Origin::Nas, want)]);
        }
    }

    /// An operation sends its own request, and its outcome names the page that asked, for a
    /// success as for a failure.
    #[test]
    fn operations_are_answered_to_their_page() {
        for op in Operation::ALL {
            let r = operation(op);
            let want = match op {
                Operation::CancelShutdown => matches!(r, Request::CancelShutdown),
                Operation::RefreshNas => matches!(r, Request::NasRefresh),
                Operation::RetryDeliveries => matches!(r, Request::RetryDeliveries(None)),
            };
            assert!(want, "{op:?}: {r:?}");
        }
        for o in Origin::ALL {
            assert_eq!(operated(o, Ok(Response::Ok)), UiEvent::Operated(o, Ok(())));
            assert_eq!(
                operated(o, Err("pipe".into())),
                UiEvent::Operated(o, Err("pipe".into()))
            );
        }
        // The tray's cancel still reaches the service, with nobody to tell.
        let p = plan(Command::Ui(UiCommand::CancelShutdown), &mut None);
        assert!(matches!(p.request, Some(Request::CancelShutdown)) && !p.from_ui);
    }

    fn ups_view() -> UpsView {
        UpsView {
            config: Default::default(),
            status: Default::default(),
            host: std::net::Ipv4Addr::new(192, 168, 137, 1),
            reservations: Vec::new(),
        }
    }

    fn ups_history() -> Response {
        Response::UpsHistory {
            samples: Vec::new(),
            stats: Default::default(),
        }
    }

    /// S6: the settings and the history of `LoadUps` are answered apart, so that a history
    /// that cannot be read does not take the settings with it (nor the other way round).
    #[test]
    fn ups_settings_and_history_are_answered_apart() {
        let settings = || UiEvent::Ups(Box::new(ups_view()));
        let history = || UiEvent::UpsHistory(Vec::new(), Default::default());
        assert_eq!(ups_loaded(Ok(ups_view()), Ok(ups_history())), [settings(), history()]);
        // The history fails: the settings still arrive, and the charts are told why.
        assert_eq!(
            ups_loaded(Ok(ups_view()), Err("database is locked".into())),
            [settings(), UiEvent::UpsHistoryFailed("database is locked".into())]
        );
        // The settings fail: the history still arrives.
        assert_eq!(
            ups_loaded(Err("pipe".into()), Ok(ups_history())),
            [UiEvent::Error(Asked::Ups, "pipe".into()), history()]
        );
        // Both fail: each with its own reason.
        assert_eq!(
            ups_loaded(Err("pipe".into()), Err("timeout".into())),
            [
                UiEvent::Error(Asked::Ups, "pipe".into()),
                UiEvent::UpsHistoryFailed("timeout".into())
            ]
        );
        // An answer of another kind is a failed history too, not an error for every page.
        assert_eq!(
            history_event(Ok(Response::Ok)),
            UiEvent::UpsHistoryFailed("unexpected answer".into())
        );
        // A zoomed range (`LoadUpsRange`) answers the same way.
        assert_eq!(
            history_event(Err("timeout".into())),
            UiEvent::UpsHistoryFailed("timeout".into())
        );
    }

    /// The service is down: retries back off from 5 s to 60 s, and start over after a
    /// connection.
    #[test]
    fn reconnect_backs_off() {
        let mut d = Duration::from_secs(5);
        let mut seen = vec![d.as_secs()];
        for _ in 0..6 {
            d = next_backoff(d);
            seen.push(d.as_secs());
        }
        assert_eq!(seen, vec![5, 10, 20, 40, 60, 60, 60]);
    }

    /// S9: a command that cannot even be handed to the link is answered at once.
    #[test]
    fn countdown_command_without_a_link() {
        use crate::countdown::{Command, Failure, Kind};
        let command = Command { kind: Kind::Now, id: 3 };
        assert_eq!(queue_countdown(None, command), Err(Failure::Unreachable));
        let (tx, rx) = unbounded_channel();
        drop(rx);
        assert_eq!(queue_countdown(Some(&tx), command), Err(Failure::Unreachable));
        let (tx, mut rx) = unbounded_channel();
        assert_eq!(queue_countdown(Some(&tx), command), Ok(()));
        assert_eq!(rx.try_recv().ok(), Some(command));
    }

    /// What the reminder window is told about its button's command.
    #[test]
    fn countdown_command_outcomes() {
        use crate::countdown::Failure;
        use nlm_ipc::protocol::ErrorCode;
        assert_eq!(countdown_outcome(Some(Ok(Response::Ok))), Ok(()));
        assert_eq!(countdown_outcome(None), Err(Failure::NoReply), "no answer in time");
        assert_eq!(
            countdown_outcome(Some(Err("pipe not found".into()))),
            Err(Failure::Unreachable)
        );
        let refused = |m: &str| {
            countdown_outcome(Some(Ok(Response::Error {
                code: ErrorCode::BadRequest,
                message: m.into(),
            })))
        };
        // C1: pressed when the countdown was already over, or the action already running.
        assert_eq!(refused("no shutdown countdown is running"), Err(Failure::Over));
        assert_eq!(
            refused("too late: the action is already running"),
            Err(Failure::TooLate)
        );
        // nlm-service/src/ups.rs:875, 880 and 890 (see `service_answers_become_reasons`).
        assert_eq!(refused("the action is already running"), Err(Failure::Running));
        assert_eq!(refused("the service is stopping"), Err(Failure::Stopping));
        assert_eq!(
            refused("the action could not be started; the countdown goes on"),
            Err(Failure::NotStarted)
        );
        assert_eq!(refused("access denied"), Err(Failure::Other("access denied".into())));
    }

    #[test]
    fn ups_run_refuses_injected_arguments() {
        let res = std::path::Path::new(r"C:\Temp\r.txt");
        assert_eq!(
            super::ups_run_args("beeper.disable", 7, res).unwrap(),
            r#"ups run beeper.disable --grant 7 --result "C:\Temp\r.txt""#
        );
        for bad in ["x --result C:\\Windows\\a --grant 1", "a\"b", "", "a b"] {
            assert!(super::ups_run_args(bad, 7, res).is_err(), "{bad:?}");
        }
    }

    /// The downloaded installer is started by an elevated nlm-cli: the unelevated shell
    /// cannot open the admin-only download folder (so ShellExecuteEx "runas" on the installer
    /// itself fails with "cannot access"). Only an installer in that folder goes on the
    /// command line.
    #[test]
    fn update_install_goes_through_the_cli() {
        let dir = r"C:\ProgramData\NasLanManager\updates";
        let res = std::path::Path::new(r"C:\Temp\r.txt");
        let ok = r"C:\ProgramData\NasLanManager\updates\NasLanManager-Setup-0.1.6-x64.exe";
        assert_eq!(
            super::update_install_args(ok, dir, 42, res).unwrap(),
            r#"update install "C:\ProgramData\NasLanManager\updates\NasLanManager-Setup-0.1.6-x64.exe" --wait-pid 42 --result "C:\Temp\r.txt""#
        );
        for bad in [
            r"C:\Users\x\NasLanManager-Setup-0.1.6-x64.exe",
            "C:\\ProgramData\\NasLanManager\\updates\\NasLanManager-Setup-1\" --result C:\\x .exe",
        ] {
            assert!(super::update_install_args(bad, dir, 42, res).is_err(), "{bad}");
        }
    }
}
