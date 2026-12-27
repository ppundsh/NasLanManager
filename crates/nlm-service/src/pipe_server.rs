//! Named-pipe server: one task per client connection.

use crate::app::App;
use log::{debug, error, info, warn};
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_ipc::pipe::create_server;
use nlm_ipc::{
    read_request, write_frame, ClientFrame, ErrorCode, Event, IpcError, Request, Response, ServerFrame, MAX_REQUEST,
};
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::{broadcast, mpsc, watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

/// Connections at once (any local user can connect; the control center uses a few).
const MAX_CLIENTS: usize = 64;

/// The pipe server ended while the service was not stopping: clients can no longer reach
/// the service.
#[derive(Debug)]
pub struct Failed {
    name: String,
    cause: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "pipe {}: {}", self.name, self.cause)
    }
}

impl std::error::Error for Failed {}

/// How long to wait before the pipe is tried again: from `first`, doubled after every failed
/// attempt, at most `max`.
#[derive(Debug, Clone, Copy)]
struct Retry {
    first: Duration,
    max: Duration,
}

const RETRY: Retry = Retry {
    first: Duration::from_secs(5),
    max: Duration::from_secs(60),
};

impl Retry {
    fn after(self, delay: Duration) -> Duration {
        delay.saturating_mul(2).min(self.max)
    }
}

/// How long a closing connection may still write what is already queued for its client.
const FLUSH: Duration = Duration::from_millis(500);

/// How long the client then has to read it before the connection is cut.
const LINGER: Duration = Duration::from_millis(100);

/// How long the console service waits, after its pipe failed, for the requests in progress.
const DRAIN: Duration = Duration::from_secs(60);

/// The waits of [`run_with`] (the tests shorten them).
#[derive(Debug, Clone, Copy)]
struct Waits {
    /// Between attempts (the installed service).
    retry: Retry,
    /// For the requests in progress after the pipe failed (the console service).
    drain: Duration,
}

/// What the connections need of the service (the tests put their own behind the pipe).
trait Backend: Send + Sync + 'static {
    fn subscribe(&self) -> broadcast::Receiver<Event>;
    fn granted(&self, pid: u32, started: u64) -> bool;
    fn handle(&self, request: Request, allowed: bool) -> impl Future<Output = Response> + Send;
}

impl Backend for App {
    fn subscribe(&self) -> broadcast::Receiver<Event> {
        App::subscribe(self)
    }

    fn granted(&self, pid: u32, started: u64) -> bool {
        App::granted(self, pid, started)
    }

    fn handle(&self, request: Request, allowed: bool) -> impl Future<Output = Response> + Send {
        App::handle(self, request, allowed)
    }
}

/// Serves `name` until `shutdown` changes.
///
/// The installed service (`dev` false) never ends because of its pipe: DHCP, the receivers
/// and the UPS shutdown must not stop with it (while the service is down any local user can
/// take the pipe's name, and a service that ends over that would never come up again). A
/// pipe that cannot be created, fails later, or whose task panics is logged at once and
/// tried again ([`RETRY`]), always as the first instance, so a pipe somebody else made is
/// never joined; each outage is one notification.
///
/// The console (development) service returns the failure instead, once the requests in
/// progress have finished; the caller shuts down.
///
/// A request that has begun always runs to its end (a network change holds its lock until
/// it is done, which the shutdown waits for): closing a connection only lets go of the pipe.
/// A stop closes nothing, the connections live as long as the process.
pub async fn run(app: Arc<App>, name: String, dev: bool, shutdown: &mut watch::Receiver<bool>) -> Result<(), Failed> {
    let reporter = app.clone();
    let report = move |failed: &Failed| {
        let n = outage_notification(failed, crate::now());
        let app = reporter.clone();
        // Not awaited: the database may be slow, the next attempt is not to wait for it.
        tokio::spawn(async move {
            if let Err(e) = app.ingest(n).await {
                warn!("the pipe outage could not be reported: {e}");
            }
        });
    };
    run_with(
        app,
        &name,
        dev,
        shutdown,
        Waits {
            retry: RETRY,
            drain: DRAIN,
        },
        create_server,
        report,
    )
    .await
}

async fn run_with<B, C, R>(
    backend: Arc<B>,
    name: &str,
    dev: bool,
    shutdown: &mut watch::Receiver<bool>,
    waits: Waits,
    create: C,
    report: R,
) -> Result<(), Failed>
where
    B: Backend,
    C: Fn(&str, bool) -> std::io::Result<NamedPipeServer> + Clone + Send + Sync + 'static,
    R: FnMut(&Failed),
{
    let stop = shutdown.clone();
    let start = move |again: bool| {
        let backend = backend.clone();
        attempt(name, &stop, again, create.clone(), move |connected, closed, busy| {
            let backend = backend.clone();
            async move {
                if let Err(e) = client(backend, connected, closed, busy).await {
                    debug!("client ended: {e}");
                }
            }
        })
    };
    if !dev {
        keep_serving(name, shutdown, waits.retry, start, report).await;
        return Ok(());
    }
    let Attempt {
        server,
        clients,
        mut busy,
        ..
    } = start(false);
    let Err(failed) = supervise(name, server, shutdown).await else {
        keep_connections(clients);
        return Ok(());
    };
    error!("{failed}: the service cannot be reached and stops");
    log::logger().flush();
    // The connections let go of the pipe; what they were doing goes on, and the shutdown
    // begins only when it is done, but no later than `drain`, and at once at a stop request
    // (Ctrl+C must not seem dead for a minute). The failure is returned in every case.
    drop(clients);
    tokio::select! {
        _ = tokio::time::timeout(waits.drain, busy.recv()) => {}
        _ = shutdown.changed() => {}
    }
    Err(failed)
}

/// At a stop the connections are not closed: as long as the process lives, a request in
/// progress keeps its client and can still answer it.
fn keep_connections(clients: watch::Sender<()>) {
    std::mem::forget(clients);
}

/// What the notification center (and the forwarding rules) get for one outage.
fn outage_notification(failed: &Failed, now: i64) -> NewNotification {
    NewNotification {
        source: Source::System,
        origin: "NasLanManager".into(),
        severity: Severity::Error,
        title: "控制中心與 nlm-cli 暫時無法連線到服務".into(),
        body: format!(
            "服務的連線管道無法使用，控制中心與 nlm-cli 暫時無法連線。\
             服務的其他功能（DHCP、通知接收與轉發、NAS 與 UPS 監控、自動關機）仍在運作。\
             服務會持續重試，恢復後不需要其他操作。\n\n原因：{failed}"
        ),
        tags: vec!["pipe".into()],
        raw: None,
        dedupe_key: None,
        received_at: now,
    }
    .clamp()
}

/// One run of the accept loop.
struct Attempt {
    server: JoinHandle<std::io::Result<()>>,
    /// Since when the pipe exists (unset: it could not be created).
    up: Arc<OnceLock<Instant>>,
    /// Dropping it makes this attempt's connections let go of the pipe.
    clients: watch::Sender<()>,
    /// Closed (`recv` gives `None`) once the accept loop, every connection and every request
    /// of this attempt has ended.
    busy: mpsc::Receiver<()>,
}

/// Starts the accept loop on `name`. `serve` gets every client, a channel that closes when
/// the [`Attempt`]'s `clients` is dropped (it must let go of the pipe then, and of nothing
/// else), and a token to hold while work is in progress. The connection's task is never
/// cancelled.
fn attempt<C, K, F>(name: &str, shutdown: &watch::Receiver<bool>, again: bool, create: C, serve: K) -> Attempt
where
    C: Fn(&str, bool) -> std::io::Result<NamedPipeServer> + Send + Sync + 'static,
    K: Fn(NamedPipeServer, watch::Receiver<()>, mpsc::Sender<()>) -> F + Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let (clients, closed) = watch::channel(());
    let (working, busy) = mpsc::channel(1);
    let up = Arc::new(OnceLock::new());
    let (name, shutdown, mark) = (name.to_string(), shutdown.clone(), up.clone());
    let server = tokio::spawn(async move {
        let handle = move |connected, permit| {
            let serving = serve(connected, closed.clone(), working.clone());
            tokio::spawn(async move {
                serving.await;
                drop(permit);
            });
        };
        let listening = || {
            let _ = mark.set(Instant::now());
            if again {
                info!("pipe {name}: served again");
            }
        };
        accept(&name, shutdown, create, handle, listening).await
    });
    Attempt {
        server,
        up,
        clients,
        busy,
    }
}

/// The installed service's loop: serves, and after a failure tries again, until `shutdown`
/// changes. `start(again)` begins an attempt, `report` gets each outage once.
///
/// An outage lasts from a failure until the pipe has stayed up for `retry.max`: a pipe that
/// comes up and fails again sooner is the same outage (no new report, the waits keep
/// growing), so a pipe that flaps cannot flood the notification center.
async fn keep_serving<S, R>(name: &str, shutdown: &mut watch::Receiver<bool>, retry: Retry, mut start: S, mut report: R)
where
    S: FnMut(bool) -> Attempt,
    R: FnMut(&Failed),
{
    let mut delay = retry.first;
    let mut outage = false;
    loop {
        let Attempt {
            server, up, clients, ..
        } = start(outage);
        let Err(failed) = supervise(name, server, shutdown).await else {
            keep_connections(clients);
            return;
        };
        // Their instances would keep the name from being created as a first instance. Only
        // the pipe is let go: the requests in progress go on (see `client`).
        drop(clients);
        if up.get().is_some_and(|since| since.elapsed() >= retry.max) {
            outage = false;
            delay = retry.first;
        }
        if outage {
            warn!("{failed}: still failing, next attempt in {} s", delay.as_secs());
        } else {
            outage = true;
            error!(
                "{failed}: the control center and nlm-cli cannot connect; the service keeps running, next attempt in {} s",
                delay.as_secs()
            );
            log::logger().flush();
            report(&failed);
        }
        // The stop must not wait for the next attempt.
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(delay) => {}
        }
        delay = retry.after(delay);
    }
}

/// Waits for the stop (`Ok`) or for the end of the accept loop, whichever comes first: an
/// error or a panic there, while not stopping, is the failure. Waiting for the stop alone
/// would leave a dead pipe unnoticed until somebody stops the service.
async fn supervise(
    name: &str,
    mut server: JoinHandle<std::io::Result<()>>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), Failed> {
    let (ended, stopping) = tokio::select! {
        biased;
        _ = shutdown.changed() => (None, true),
        r = &mut server => (Some(r), *shutdown.borrow() || shutdown.has_changed().is_err()),
    };
    let ended = match ended {
        Some(r) => r,
        None => server.await,
    };
    let cause = match ended {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(e)) => e.to_string(),
        Err(e) => format!("the server task ended: {e}"),
    };
    if stopping {
        // On the way down: reported, and the stop goes on as usual.
        error!("pipe server: {cause}");
        return Ok(());
    }
    Err(Failed {
        name: name.to_string(),
        cause,
    })
}

/// The accept loop: `create` makes each server instance (the first one with `first` set),
/// `listening` is called once that one exists, `handle` gets every connected client with its
/// slot. Ends with `Ok` when `shutdown` changes, with the error when an instance cannot be
/// created or connected.
async fn accept<C, H, L>(
    name: &str,
    mut shutdown: watch::Receiver<bool>,
    create: C,
    mut handle: H,
    listening: L,
) -> std::io::Result<()>
where
    C: Fn(&str, bool) -> std::io::Result<NamedPipeServer>,
    H: FnMut(NamedPipeServer, OwnedSemaphorePermit),
    L: FnOnce(),
{
    let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
    let mut server = create(name, true)?;
    info!("listening on {name}");
    listening();
    loop {
        tokio::select! {
            r = server.connect() => r?,
            _ = shutdown.changed() => return Ok(()),
        }
        let connected = server;
        server = create(name, false)?;
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            warn!("too many pipe clients: one refused");
            drop(connected);
            continue;
        };
        handle(connected, permit);
    }
}

/// Sends one frame. One that cannot be sent as it is (over the frame limit; nothing of it has
/// been written then) does not end the connection: a client waiting for an answer gets an
/// error instead, an event is left out. The error is that of the connection itself.
async fn send_frame<W: tokio::io::AsyncWrite + Unpin>(wr: &mut W, frame: &ServerFrame) -> Result<(), IpcError> {
    let why = match write_frame(wr, frame).await {
        Err(e @ (IpcError::TooLarge(_) | IpcError::Json(_))) => e,
        r => return r,
    };
    match frame {
        ServerFrame::Reply { id, .. } => {
            warn!("an answer could not be sent: {why}");
            let body = Response::error(ErrorCode::Internal, "the answer is too large to be sent");
            write_frame(wr, &ServerFrame::Reply { id: *id, body }).await
        }
        ServerFrame::Event(_) => {
            warn!("an event was left out: {why}");
            Ok(())
        }
    }
}

/// Writes the frames queued for one client, until the queue closes or `closing` ends: the write
/// half (and with it the pipe instance) must not outlive the attempt it belongs to, or the
/// pipe could not be created anew as the first instance.
///
/// Once `closing` has ended, what is already queued (and the frame being written) gets [`FLUSH`], the
/// client [`LINGER`] to read it, and then `disconnect` cuts the connection. Dropping the
/// write half would not do: a write the client does not read stays pending, and the
/// instance stays open with it, for as long as the client likes.
///
/// A write that fails cuts the connection as well: the read half would keep it open, and the
/// client waiting for an answer that never comes.
async fn write_frames<W, D>(
    mut wr: W,
    mut frames: mpsc::Receiver<ServerFrame>,
    closing: impl Future<Output = ()>,
    disconnect: D,
) where
    W: tokio::io::AsyncWrite + Unpin,
    D: FnOnce(),
{
    let writing = async {
        while let Some(frame) = frames.recv().await {
            send_frame(&mut wr, &frame).await?;
        }
        Ok::<(), IpcError>(())
    };
    tokio::pin!(writing);
    tokio::select! {
        biased;
        _ = closing => {}
        r = &mut writing => {
            if let Err(e) = r {
                debug!("writing to a client failed: {e}");
                disconnect();
            }
            return;
        }
    }
    if tokio::time::timeout(FLUSH, writing).await.is_ok() {
        tokio::time::sleep(LINGER).await;
    }
    // The write half is still owned here.
    disconnect();
}

/// How a connection's loop ended.
enum End {
    /// The client left, or cannot be written to.
    Left,
    /// The attempt ended.
    Closed,
    /// A request panicked.
    Panicked,
    /// What the client sent is not a request (too large, too slow, not a frame), or could
    /// not be read: where its next frame would begin is no longer known.
    Unreadable(nlm_ipc::IpcError),
}

/// One connection. It ends when the client leaves or when `closed` closes; either way only
/// the pipe is given up. Every request runs in a task of its own that nothing cancels: the
/// connection may be gone (then the answer is lost), the request still runs to its end.
async fn client<B: Backend>(
    app: Arc<B>,
    pipe: NamedPipeServer,
    mut closed: watch::Receiver<()>,
    busy: mpsc::Sender<()>,
) -> Result<(), nlm_ipc::IpcError> {
    // The client's elevation: from its own token, read by impersonation once its first
    // message has arrived (not from its process id, which could be reused, L7).
    let raw = {
        use std::os::windows::io::AsRawHandle;
        pipe.as_raw_handle() as isize
    };
    let mut elevated: Option<bool> = None;
    // For grants: the peer and when it started (a reused id is another process).
    let peer = nlm_ipc::pipe::client_pid(&pipe).and_then(|p| Some((p, nlm_ipc::pipe::process_started(p)?)));
    let (mut rd, wr) = tokio::io::split(pipe);
    let (out_tx, out_rx) = mpsc::channel::<ServerFrame>(64);

    let disconnect = move || {
        // SAFETY: called by the writer while it owns the write half, so the handle is open.
        unsafe { windows_sys::Win32::System::Pipes::DisconnectNamedPipe(raw as _) };
    };
    // The writer closes the connection (queued frames, then the cut) when the attempt ends,
    // or when this task says so by dropping `cut`.
    let (cut, mut cutting) = watch::channel(());
    let closing = {
        let mut closed = closed.clone();
        async move {
            tokio::select! {
                _ = closed.changed() => {}
                _ = cutting.changed() => {}
            }
        }
    };
    let writer = tokio::spawn(write_frames(wr, out_rx, closing, disconnect));

    let mut subscribed = false;
    let end = loop {
        let frame = tokio::select! {
            frame = read_request::<_, ClientFrame>(&mut rd, MAX_REQUEST) => frame,
            _ = closed.changed() => break End::Closed,
        };
        let frame = match frame {
            Ok(Some(frame)) => frame,
            Ok(None) => break End::Left,
            Err(e) => break End::Unreadable(e),
        };
        if matches!(frame.body, Request::Subscribe) && !subscribed {
            subscribed = true;
            let mut events = app.subscribe();
            let tx = out_tx.clone();
            let mut closed = closed.clone();
            tokio::spawn(async move {
                loop {
                    let event = tokio::select! {
                        event = events.recv() => event,
                        _ = closed.changed() => break,
                    };
                    match event {
                        Ok(e) => {
                            let sent = tokio::select! {
                                sent = tx.send(ServerFrame::Event(e)) => sent.is_ok(),
                                _ = closed.changed() => false,
                            };
                            if !sent {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!("client lagged by {n} events")
                        }
                        Err(_) => break,
                    }
                }
            });
            let _ = out_tx
                .send(ServerFrame::Reply {
                    id: frame.id,
                    body: Response::Ok,
                })
                .await;
            continue;
        }
        // SAFETY: `raw` is this connection's server handle, kept open by `rd`/`wr` for the loop.
        let elevated = *elevated.get_or_insert_with(|| unsafe { nlm_ipc::pipe::client_token_elevated(raw as _) });
        let allowed = elevated || (frame.body.grantable() && peer.is_some_and(|(p, s)| app.granted(p, s)));
        // A task of its own: leaving this loop (or anything else that happens to the
        // connection) drops only the handle to it, never the request.
        let request = {
            let (app, busy) = (app.clone(), busy.clone());
            tokio::spawn(async move {
                let body = app.handle(frame.body, allowed).await;
                drop(busy);
                body
            })
        };
        let body = tokio::select! {
            body = request => body,
            _ = closed.changed() => break End::Closed,
        };
        // A request that panicked: the client gets no answer and the connection is closed.
        let Ok(body) = body else { break End::Panicked };
        let sent = tokio::select! {
            sent = out_tx.send(ServerFrame::Reply { id: frame.id, body }) => sent.is_ok(),
            _ = closed.changed() => break End::Closed,
        };
        if !sent {
            break End::Left;
        }
    };
    let ended = match end {
        // Its end of the pipe is gone: whatever is still queued has nowhere to go.
        End::Left => {
            writer.abort();
            Ok(())
        }
        // The writer ends by itself, after what was queued (see `write_frames`).
        End::Closed => Ok(()),
        // The client may still be there, and may not be reading: aborting the writer would
        // leave a pending write, and the instance with it, with nothing left to watch
        // `closed`. The writer cuts the connection instead, now. Before the queue closes,
        // so that it cannot take the queue's end for the client's leaving.
        End::Panicked => {
            drop(cut);
            Ok(())
        }
        // Nothing more can be read from this client, so it is cut as well, now: left open
        // (a subscribed client's connection would be, its events keep the writer going) it
        // would look alive and never answer again.
        End::Unreadable(e) => {
            drop(cut);
            Err(e)
        }
    };
    drop(out_tx);
    ended
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;
    use tokio::io::AsyncReadExt;
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};

    /// Long enough for a loaded machine; a server that waits for a stop never gets there.
    const SOON: Duration = Duration::from_secs(10);
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_PIPE_BUSY: i32 = 231;

    /// A pipe of this test only (not the service's nor the development name).
    fn scratch_name() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        format!(r"\\.\pipe\nlm-service-test-{}-{n}", std::process::id())
    }

    /// A real instance, with the default security (these tests are about the loop, not the
    /// descriptor, and the service's descriptor cannot be created without elevation).
    fn real(name: &str, first: bool) -> io::Result<NamedPipeServer> {
        ServerOptions::new().first_pipe_instance(first).create(name)
    }

    fn denied(_: &str, _: bool) -> io::Result<NamedPipeServer> {
        Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED))
    }

    /// Creates the first instance, fails on every later one.
    fn first_only(name: &str, first: bool) -> io::Result<NamedPipeServer> {
        if first {
            real(name, true)
        } else {
            denied(name, false)
        }
    }

    fn ignore(_: NamedPipeServer, _: OwnedSemaphorePermit) {}

    async fn client(name: &str) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
        for _ in 0..200 {
            match ClientOptions::new().open(name) {
                // Not created yet, or between a client and the next instance.
                Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                r => return r,
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }

    fn spawn_accept<C>(name: &str, stop: &watch::Receiver<bool>, create: C) -> JoinHandle<io::Result<()>>
    where
        C: Fn(&str, bool) -> io::Result<NamedPipeServer> + Send + Sync + 'static,
    {
        let (name, stop) = (name.to_string(), stop.clone());
        tokio::spawn(async move { accept(&name, stop, create, ignore, || {}).await })
    }

    #[tokio::test]
    async fn a_pipe_that_cannot_be_created_ends_the_loop_with_the_error() {
        let (_tx, rx) = watch::channel(false);
        let r = tokio::time::timeout(SOON, accept(&scratch_name(), rx, denied, ignore, || {})).await;
        let e = r.expect("no stop is needed").expect_err("the error is returned");
        assert_eq!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED));
    }

    #[tokio::test]
    async fn a_pipe_that_fails_later_ends_the_loop_with_the_error() {
        let (_tx, rx) = watch::channel(false);
        let name = scratch_name();
        let server = spawn_accept(&name, &rx, first_only);
        let _c = client(&name).await.expect("the first instance serves");
        let r = tokio::time::timeout(SOON, server).await.expect("no stop is needed");
        let e = r.unwrap().expect_err("the error is returned");
        assert_eq!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED));
    }

    /// The stop signal is never sent: the failure alone must end the wait, and say which pipe
    /// and what the system answered.
    #[tokio::test]
    async fn a_pipe_that_cannot_be_created_is_a_failure_without_a_stop() {
        let (_tx, mut rx) = watch::channel(false);
        let name = scratch_name();
        let server = spawn_accept(&name, &rx, denied);
        let r = tokio::time::timeout(SOON, supervise(&name, server, &mut rx)).await;
        let failed = r.expect("it does not wait for a stop").expect_err("a failure");
        let text = failed.to_string();
        assert!(text.contains(&name), "{text}");
        assert!(text.contains("os error 5"), "{text}");
    }

    #[tokio::test]
    async fn a_pipe_that_fails_later_is_a_failure_without_a_stop() {
        let (_tx, mut rx) = watch::channel(false);
        let name = scratch_name();
        let server = spawn_accept(&name, &rx, first_only);
        let connecting = name.clone();
        let c = tokio::spawn(async move { client(&connecting).await });
        let r = tokio::time::timeout(SOON, supervise(&name, server, &mut rx)).await;
        let failed = r.expect("it does not wait for a stop").expect_err("a failure");
        let text = failed.to_string();
        assert!(text.contains(&name) && text.contains("os error 5"), "{text}");
        drop(c);
    }

    #[tokio::test]
    async fn a_server_that_panics_is_a_failure_without_a_stop() {
        let (_tx, mut rx) = watch::channel(false);
        let server: JoinHandle<io::Result<()>> = tokio::spawn(async { panic!("the accept loop is gone") });
        let r = tokio::time::timeout(SOON, supervise("the-pipe", server, &mut rx)).await;
        let failed = r.expect("it does not wait for a stop").expect_err("a failure");
        assert!(failed.to_string().contains("the-pipe"), "{failed}");
    }

    /// A stop is not a failure, and the pipe is served until then.
    #[tokio::test]
    async fn a_stop_ends_the_wait_without_a_failure() {
        let (tx, mut rx) = watch::channel(false);
        let name = scratch_name();
        let server = spawn_accept(&name, &rx, real);
        let _c = client(&name).await.expect("served");
        let _c2 = client(&name).await.expect("still served after a client");
        let waiting = supervise(&name, server, &mut rx);
        tokio::pin!(waiting);
        let early = tokio::time::timeout(Duration::from_millis(300), &mut waiting).await;
        assert!(early.is_err(), "it runs until told to stop");
        tx.send(true).unwrap();
        let r = tokio::time::timeout(SOON, waiting).await;
        assert!(r.expect("the stop ends it").is_ok());
        let gone = ClientOptions::new().open(&name).expect_err("no instance is left");
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    /// An error on the way down (the stop was already requested) stays a normal stop.
    #[tokio::test]
    async fn an_error_while_stopping_is_not_a_failure() {
        let (tx, mut rx) = watch::channel(false);
        let mut stop = rx.clone();
        let server = tokio::spawn(async move {
            let _ = stop.changed().await;
            Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED))
        });
        tx.send(true).unwrap();
        let r = tokio::time::timeout(SOON, supervise("the-pipe", server, &mut rx)).await;
        assert!(r.expect("the stop ends it").is_ok());
    }

    /// The sender is gone (the process is ending): as before, that is a stop.
    #[tokio::test]
    async fn a_closed_stop_channel_is_a_stop() {
        let (tx, mut rx) = watch::channel(false);
        let name = scratch_name();
        let server = spawn_accept(&name, &rx, real);
        let _c = client(&name).await.expect("served");
        drop(tx);
        let r = tokio::time::timeout(SOON, supervise(&name, server, &mut rx)).await;
        assert!(r.expect("it ends").is_ok());
    }

    // ---- the installed service: it keeps running and tries again ----

    enum Step {
        Deny,
        Panic,
    }

    /// What the system answers to each attempt, and what was asked of it.
    #[derive(Clone, Default)]
    struct Script {
        /// The next first instances; once empty they are created for real.
        firsts: Arc<Mutex<VecDeque<Step>>>,
        /// Every first instance is refused.
        never: Arc<AtomicBool>,
        /// Instances after the first are refused (a failure while serving).
        later_fail: Arc<AtomicBool>,
        /// Every call: `first`, and when.
        calls: Arc<Mutex<Vec<(bool, Instant)>>>,
    }

    impl Script {
        fn failing(steps: impl IntoIterator<Item = Step>) -> Self {
            let s = Self::default();
            s.firsts.lock().unwrap().extend(steps);
            s
        }

        fn create(&self, name: &str, first: bool) -> io::Result<NamedPipeServer> {
            self.calls.lock().unwrap().push((first, Instant::now()));
            if !first {
                return if self.later_fail.load(Ordering::SeqCst) {
                    denied(name, false)
                } else {
                    real(name, false)
                };
            }
            if self.never.load(Ordering::SeqCst) {
                return denied(name, true);
            }
            let step = self.firsts.lock().unwrap().pop_front();
            match step {
                Some(Step::Deny) => denied(name, true),
                Some(Step::Panic) => panic!("the accept loop is gone"),
                // As the service does: only as the first instance of the name.
                None => real(name, true),
            }
        }

        fn firsts_asked(&self) -> Vec<Instant> {
            let calls = self.calls.lock().unwrap();
            calls.iter().filter(|(first, _)| *first).map(|(_, t)| *t).collect()
        }
    }

    type Reports = Arc<Mutex<Vec<String>>>;

    /// The service's loop on a scratch pipe; like the service, each client's connection is
    /// kept until the client leaves or the attempt ends.
    fn spawn_service(
        name: &str,
        stop: &watch::Receiver<bool>,
        retry: Retry,
        script: &Script,
    ) -> (JoinHandle<()>, Reports) {
        let reports = Reports::default();
        let (seen, pipe, attempts, script) = (reports.clone(), name.to_string(), stop.clone(), script.clone());
        let (name, mut stop) = (name.to_string(), stop.clone());
        let task = tokio::spawn(async move {
            let start = move |again: bool| {
                let script = script.clone();
                let create = move |name: &str, first: bool| script.create(name, first);
                attempt(
                    &pipe,
                    &attempts,
                    again,
                    create,
                    |connected, mut closed, _busy| async move {
                        let _held = connected;
                        let _ = closed.changed().await;
                    },
                )
            };
            let report = move |failed: &Failed| seen.lock().unwrap().push(failed.to_string());
            keep_serving(&name, &mut stop, retry, start, report).await
        });
        (task, reports)
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + SOON;
        while !done() {
            assert!(Instant::now() < end, "not within {SOON:?}: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    fn quick(first: u64, max: u64) -> Retry {
        Retry {
            first: Duration::from_millis(first),
            max: Duration::from_millis(max),
        }
    }

    #[test]
    fn the_retry_delay_doubles_from_five_seconds_up_to_a_minute() {
        let mut delay = RETRY.first;
        let mut secs = vec![];
        for _ in 0..8 {
            secs.push(delay.as_secs());
            delay = RETRY.after(delay);
        }
        assert_eq!(secs, [5, 10, 20, 40, 60, 60, 60, 60]);
        assert_eq!(RETRY.after(Duration::MAX), RETRY.max);
    }

    #[tokio::test]
    async fn a_pipe_that_cannot_be_created_is_tried_again_until_it_serves() {
        let (tx, rx) = watch::channel(false);
        let name = scratch_name();
        let script = Script::failing([Step::Deny, Step::Deny, Step::Deny, Step::Deny]);
        let retry = quick(20, 50);
        let (service, reports) = spawn_service(&name, &rx, retry, &script);
        let _c = client(&name).await.expect("it serves in the end");
        assert!(!service.is_finished(), "the service did not end over its pipe");
        // One outage, one report, however many attempts it took.
        let seen = reports.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].contains(&name) && seen[0].contains("os error 5"), "{seen:?}");
        // Every attempt asked for the first instance; the waits grow, up to the limit.
        let asked = script.firsts_asked();
        assert_eq!(asked.len(), 5);
        let waits: Vec<Duration> = asked.windows(2).map(|w| w[1] - w[0]).collect();
        for (wait, least) in waits.iter().zip([20, 40, 50, 50]) {
            assert!(*wait >= Duration::from_millis(least), "{waits:?}");
        }
        // Not doubled past the limit (80 ms, were it not capped), with room for a busy machine.
        assert!(
            waits[3] < Duration::from_millis(80) || waits[3] < waits[2] * 2,
            "{waits:?}"
        );
        tx.send(true).unwrap();
        tokio::time::timeout(SOON, service)
            .await
            .expect("the stop ends it")
            .unwrap();
    }

    #[tokio::test]
    async fn a_panic_of_the_accept_loop_is_tried_again_too() {
        let (_tx, rx) = watch::channel(false);
        let name = scratch_name();
        let script = Script::failing([Step::Panic]);
        let (service, reports) = spawn_service(&name, &rx, quick(10, 20), &script);
        let _c = client(&name).await.expect("it serves in the end");
        assert!(!service.is_finished());
        let seen = reports.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].contains(&name) && seen[0].contains("task"), "{seen:?}");
    }

    /// A failure while serving: reported once, the clients of the dead attempt are dropped
    /// (their instances would keep the name from being created anew as a first instance),
    /// the pipe comes back, and a later failure is a new outage with a report of its own.
    #[tokio::test]
    async fn a_pipe_that_fails_while_serving_comes_back_and_each_outage_is_reported_once() {
        let (_tx, rx) = watch::channel(false);
        let name = scratch_name();
        let script = Script::default();
        let retry = quick(20, 40);
        let (service, reports) = spawn_service(&name, &rx, retry, &script);
        let count = || reports.lock().unwrap().len();

        let mut old = client(&name).await.expect("served");
        tokio::time::sleep(Duration::from_millis(80)).await;
        script.later_fail.store(true, Ordering::SeqCst);
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        until("the first outage is reported", || count() == 1).await;
        script.later_fail.store(false, Ordering::SeqCst);
        let mut buf = [0u8; 1];
        let end = tokio::time::timeout(SOON, old.read(&mut buf))
            .await
            .expect("the old client is dropped");
        assert!(matches!(end, Ok(0) | Err(_)), "{end:?}");

        let _again = client(&name).await.expect("served again");
        assert!(!service.is_finished());
        assert_eq!(count(), 1);
        assert!(script.calls.lock().unwrap().iter().filter(|(first, _)| *first).count() >= 2);

        tokio::time::sleep(Duration::from_millis(80)).await;
        script.later_fail.store(true, Ordering::SeqCst);
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        until("the second outage is reported", || count() == 2).await;
        assert!(!service.is_finished());
    }

    /// A pipe that comes up and fails again right away is still the same outage: one report,
    /// and the waits keep growing.
    #[tokio::test]
    async fn a_pipe_that_does_not_stay_up_is_the_same_outage() {
        let (_tx, rx) = watch::channel(false);
        let name = scratch_name();
        let script = Script::default();
        // "Stays up" means longer than the longest wait: far more than this test takes.
        let retry = quick(10, 60_000);
        let (_service, reports) = spawn_service(&name, &rx, retry, &script);
        script.later_fail.store(true, Ordering::SeqCst);
        for round in 1..=3 {
            let _trigger = client(&name).await.expect("the waiting instance takes it");
            until("the next attempt", || script.firsts_asked().len() > round).await;
        }
        assert_eq!(reports.lock().unwrap().len(), 1);
        let asked = script.firsts_asked();
        assert!(
            asked[3] - asked[2] >= Duration::from_millis(40),
            "the third wait is 40 ms"
        );
    }

    /// The wait between attempts (5 s here, as in the service) ends with the stop.
    #[tokio::test]
    async fn a_stop_interrupts_the_wait_for_the_next_attempt() {
        let (tx, rx) = watch::channel(false);
        let name = scratch_name();
        let script = Script::default();
        script.never.store(true, Ordering::SeqCst);
        let (service, reports) = spawn_service(&name, &rx, RETRY, &script);
        until("the outage is reported", || reports.lock().unwrap().len() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let asked = Instant::now();
        tx.send(true).unwrap();
        tokio::time::timeout(SOON, service)
            .await
            .expect("the stop ends it")
            .unwrap();
        assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
        assert_eq!(script.firsts_asked().len(), 1, "no attempt after the stop");
    }

    #[test]
    fn an_outage_is_an_error_from_the_system_that_says_what_still_works() {
        let failed = Failed {
            name: r"\\.\pipe\NasLanManager".into(),
            cause: "denied (os error 5)".into(),
        };
        let n = outage_notification(&failed, 1234);
        assert_eq!(n.source, Source::System);
        assert_eq!(n.severity, Severity::Error);
        assert_eq!(n.received_at, 1234);
        assert_eq!(n.dedupe_key, None, "a later outage is not merged into an earlier one");
        assert!(
            n.title.contains("控制中心") && n.title.contains("nlm-cli"),
            "{}",
            n.title
        );
        assert!(n.body.contains("仍在運作"), "{}", n.body);
        assert!(
            n.body.contains(r"\\.\pipe\NasLanManager") && n.body.contains("os error 5"),
            "{}",
            n.body
        );
    }

    /// The writer of a connection ends with its attempt, though frames could still come.
    #[tokio::test]
    async fn the_writer_of_a_client_ends_when_the_attempt_does() {
        let (wr, _rd) = tokio::io::duplex(64);
        let (frames, queue) = mpsc::channel::<ServerFrame>(4);
        let (attempt, closed) = watch::channel(());
        let writer = tokio::spawn(write_frames(wr, queue, gone(closed), || {}));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!writer.is_finished(), "it runs while the attempt does");
        drop(attempt);
        tokio::time::timeout(SOON, writer).await.expect("it ends").unwrap();
        drop(frames);
    }

    // ---- requests in progress, and clients that do not read ----

    /// Stands in for the service behind the pipe. `Request::Status` is the slow one: like a
    /// network change it holds a lock from start to end, and ends when the test lets it.
    struct Fake {
        net: tokio::sync::Mutex<()>,
        started: AtomicBool,
        finish: Semaphore,
        done: AtomicBool,
        events: broadcast::Sender<Event>,
    }

    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                net: Default::default(),
                started: AtomicBool::new(false),
                finish: Semaphore::new(0),
                done: AtomicBool::new(false),
                events: broadcast::channel(1024).0,
            })
        }

        fn working(&self) -> bool {
            self.net.try_lock().is_err() && !self.done.load(Ordering::SeqCst)
        }
    }

    impl Backend for Fake {
        fn subscribe(&self) -> broadcast::Receiver<Event> {
            self.events.subscribe()
        }

        fn granted(&self, _: u32, _: u64) -> bool {
            false
        }

        async fn handle(&self, request: Request, _: bool) -> Response {
            if matches!(request, Request::Counts) {
                panic!("the request is gone");
            }
            if let Request::UpsScan(size) = &request {
                return Response::Names(vec!["x".repeat(size.parse().unwrap())]);
            }
            if matches!(request, Request::Status) {
                let _held = self.net.lock().await;
                self.started.store(true, Ordering::SeqCst);
                self.finish.acquire().await.unwrap().forget();
                self.done.store(true, Ordering::SeqCst);
            }
            Response::Ok
        }
    }

    /// Ends when the attempt does.
    async fn gone(mut closed: watch::Receiver<()>) {
        let _ = closed.changed().await;
    }

    type Client = tokio::net::windows::named_pipe::NamedPipeClient;
    type Running = JoinHandle<Result<(), Failed>>;

    fn spawn_run(
        dev: bool,
        name: &str,
        stop: &watch::Receiver<bool>,
        script: &Script,
        fake: &Arc<Fake>,
        drain: Duration,
    ) -> (Running, Reports) {
        let reports = Reports::default();
        let (seen, name, mut stop, script, fake) = (
            reports.clone(),
            name.to_string(),
            stop.clone(),
            script.clone(),
            fake.clone(),
        );
        let task = tokio::spawn(async move {
            let create = move |name: &str, first: bool| script.create(name, first);
            let report = move |failed: &Failed| seen.lock().unwrap().push(failed.to_string());
            let waits = Waits {
                retry: quick(20, 40),
                drain,
            };
            run_with(fake, &name, dev, &mut stop, waits, create, report).await
        });
        (task, reports)
    }

    async fn ask(c: &mut Client, id: u64, body: Request) {
        write_frame(c, &ClientFrame { id, body })
            .await
            .expect("the request is sent");
    }

    async fn answer(c: &mut Client) -> Option<u64> {
        let frame = tokio::time::timeout(SOON, nlm_ipc::read_frame::<_, ServerFrame>(c))
            .await
            .expect("in time");
        match frame {
            Ok(Some(ServerFrame::Reply { id, .. })) => Some(id),
            _ => None,
        }
    }

    /// A client with a slow request under way (the lock is held).
    async fn client_with_a_request_in_progress(name: &str, fake: &Fake) -> Client {
        let mut c = client(name).await.expect("served");
        ask(&mut c, 7, Request::Status).await;
        until("the request has begun", || fake.started.load(Ordering::SeqCst)).await;
        assert!(fake.working());
        c
    }

    /// As before this task: a stop ends the pipe server and nothing else. The request goes
    /// on holding its lock (the shutdown waits for it) and its client still gets the answer.
    #[tokio::test]
    async fn a_stop_does_not_cancel_a_request_in_progress() {
        for dev in [false, true] {
            let (tx, rx) = watch::channel(false);
            let (name, fake) = (scratch_name(), Fake::new());
            let (run, _) = spawn_run(dev, &name, &rx, &Script::default(), &fake, DRAIN);
            let mut c = client_with_a_request_in_progress(&name, &fake).await;
            tx.send(true).unwrap();
            let ended = tokio::time::timeout(SOON, run)
                .await
                .expect("the stop ends it")
                .unwrap();
            assert!(ended.is_ok(), "dev {dev}");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(fake.working(), "dev {dev}: still running, the lock still held");
            fake.finish.add_permits(1);
            assert_eq!(answer(&mut c).await, Some(7), "dev {dev}: the connection was kept");
            assert!(fake.done.load(Ordering::SeqCst));
        }
    }

    /// The installed service: the pipe fails while a request runs. The connection is closed
    /// and the pipe comes back while the request is still running, lock held, to its end.
    #[tokio::test]
    async fn a_failing_pipe_does_not_cancel_a_request_in_progress() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake, script) = (scratch_name(), Fake::new(), Script::default());
        let (run, reports) = spawn_run(false, &name, &rx, &script, &fake, DRAIN);
        let mut c = client_with_a_request_in_progress(&name, &fake).await;
        script.later_fail.store(true, Ordering::SeqCst);
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        until("the outage is reported", || reports.lock().unwrap().len() == 1).await;
        script.later_fail.store(false, Ordering::SeqCst);
        assert_eq!(
            answer(&mut c).await,
            None,
            "the old connection is closed, without an answer"
        );
        let _again = client(&name).await.expect("served again, the request still running");
        assert!(fake.working(), "still running, the lock still held");
        assert!(!run.is_finished());
        fake.finish.add_permits(1);
        until("the request ran to its end", || fake.done.load(Ordering::SeqCst)).await;
    }

    /// The console service: its pipe fails while a request runs. It reports the failure only
    /// when the request is done, so the shutdown that follows finds nothing in progress.
    #[tokio::test]
    async fn the_console_service_ends_over_its_pipe_only_after_the_requests_in_progress() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake, script) = (scratch_name(), Fake::new(), Script::default());
        let (run, reports) = spawn_run(true, &name, &rx, &script, &fake, DRAIN);
        let mut c = client_with_a_request_in_progress(&name, &fake).await;
        script.later_fail.store(true, Ordering::SeqCst);
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        assert_eq!(answer(&mut c).await, None, "the connection is closed");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!run.is_finished(), "it waits for the request");
        assert!(fake.working(), "still running, the lock still held");
        fake.finish.add_permits(1);
        let ended = tokio::time::timeout(SOON, run).await.expect("then it ends").unwrap();
        let failed = ended.expect_err("the console service reports the failure");
        assert!(failed.to_string().contains(&name), "{failed}");
        assert!(fake.done.load(Ordering::SeqCst), "the request ran to its end first");
        assert!(
            reports.lock().unwrap().is_empty(),
            "no notification in the console mode"
        );
    }

    /// A subscribed client that stops reading: its pipe buffer and its queue fill up, the
    /// writer is stuck in a write. The instance must be given up all the same, or the pipe
    /// could not come back as a first instance.
    #[tokio::test]
    async fn a_client_that_does_not_read_cannot_hold_a_failed_pipe() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake, script) = (scratch_name(), Fake::new(), Script::default());
        let (run, reports) = spawn_run(false, &name, &rx, &script, &fake, DRAIN);
        let mut deaf = client(&name).await.expect("served");
        ask(&mut deaf, 1, Request::Subscribe).await;
        assert_eq!(answer(&mut deaf).await, Some(1));
        // Far more than the pipe (64 KiB) and the queue (64 frames) take.
        let flood = fake.clone();
        let flooding = tokio::spawn(async move {
            loop {
                for _ in 0..64 {
                    let _ = flood.events.send(Event::Counts(Default::default()));
                }
                tokio::task::yield_now().await;
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        script.later_fail.store(true, Ordering::SeqCst);
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        until("the outage is reported", || reports.lock().unwrap().len() == 1).await;
        script.later_fail.store(false, Ordering::SeqCst);
        let _again = client(&name)
            .await
            .expect("served again though the old client never read");
        assert!(!run.is_finished());
        flooding.abort();
        drop(deaf);
    }

    #[tokio::test]
    async fn a_writer_stuck_in_a_write_ends_soon_after_the_attempt() {
        // Room for a few bytes, and nobody reads.
        let (wr, _rd) = tokio::io::duplex(8);
        let (frames, queue) = mpsc::channel::<ServerFrame>(4);
        let (attempt, closed) = watch::channel(());
        let cut = Arc::new(AtomicBool::new(false));
        let cutting = cut.clone();
        let writer = tokio::spawn(write_frames(wr, queue, gone(closed), move || {
            cutting.store(true, Ordering::SeqCst)
        }));
        let reply = |id| ServerFrame::Reply { id, body: Response::Ok };
        frames.send(reply(1)).await.unwrap();
        frames.send(reply(2)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!writer.is_finished(), "stuck in the first write");
        let closing = Instant::now();
        drop(attempt);
        tokio::time::timeout(SOON, writer).await.expect("it ends").unwrap();
        assert!(
            closing.elapsed() < FLUSH + Duration::from_secs(2),
            "{:?}",
            closing.elapsed()
        );
    }

    /// What was already queued when the attempt ended still reaches a client that reads.
    #[tokio::test]
    async fn the_writer_sends_what_was_queued_before_it_ends() {
        let (wr, mut rd) = tokio::io::duplex(8);
        let (frames, queue) = mpsc::channel::<ServerFrame>(4);
        let (attempt, closed) = watch::channel(());
        let writer = tokio::spawn(write_frames(wr, queue, gone(closed), || {}));
        for id in 1..=3 {
            let body = Response::Ok;
            frames.send(ServerFrame::Reply { id, body }).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(attempt);
        drop(frames);
        let mut ids = vec![];
        while let Ok(Some(ServerFrame::Reply { id, .. })) = nlm_ipc::read_frame::<_, ServerFrame>(&mut rd).await {
            ids.push(id);
        }
        assert_eq!(ids, [1, 2, 3]);
        tokio::time::timeout(SOON, writer).await.expect("it ends").unwrap();
    }

    /// The console service waiting for a request after its pipe failed: a stop request ends
    /// the wait at once (Ctrl+C), the failure is still what it returns, and the request is
    /// not cancelled.
    #[tokio::test]
    async fn a_stop_ends_the_console_services_wait_for_requests_at_once() {
        let (tx, rx) = watch::channel(false);
        let (name, fake, script) = (scratch_name(), Fake::new(), Script::default());
        let (run, _) = spawn_run(true, &name, &rx, &script, &fake, DRAIN);
        let mut c = client_with_a_request_in_progress(&name, &fake).await;
        script.later_fail.store(true, Ordering::SeqCst);
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        assert_eq!(answer(&mut c).await, None, "the connection is closed");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!run.is_finished(), "it waits for the request");
        let asked = Instant::now();
        tx.send(true).unwrap();
        let ended = tokio::time::timeout(SOON, run)
            .await
            .expect("the stop ends the wait")
            .unwrap();
        assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
        assert!(ended.is_err(), "it is still the failure that ended the service");
        assert!(fake.working(), "the request goes on, the lock still held");
        fake.finish.add_permits(1);
    }

    /// A request that never ends does not keep the console service: after the limit it
    /// returns the failure, the request still running.
    #[tokio::test]
    async fn the_console_services_wait_for_requests_has_a_limit() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake, script) = (scratch_name(), Fake::new(), Script::default());
        let limit = Duration::from_millis(300);
        let (run, _) = spawn_run(true, &name, &rx, &script, &fake, limit);
        let mut c = client_with_a_request_in_progress(&name, &fake).await;
        script.later_fail.store(true, Ordering::SeqCst);
        let failing = Instant::now();
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        let ended = tokio::time::timeout(SOON, run)
            .await
            .expect("the limit ends the wait")
            .unwrap();
        assert!(
            failing.elapsed() >= limit,
            "not before the limit: {:?}",
            failing.elapsed()
        );
        assert!(ended.is_err());
        assert!(fake.working(), "the request goes on, the lock still held");
        assert_eq!(answer(&mut c).await, None);
        fake.finish.add_permits(1);
    }

    /// A request panics while its client, subscribed, does not read and does not leave. The
    /// connection must be cut then and there: afterwards nothing watches it any more, and a
    /// pending write would keep its instance, and the pipe from coming back, for good.
    #[tokio::test]
    async fn a_request_that_panics_cuts_a_client_that_does_not_read() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake, script) = (scratch_name(), Fake::new(), Script::default());
        let (run, reports) = spawn_run(false, &name, &rx, &script, &fake, DRAIN);
        let mut deaf = client(&name).await.expect("served");
        ask(&mut deaf, 1, Request::Subscribe).await;
        assert_eq!(answer(&mut deaf).await, Some(1));
        let flood = fake.clone();
        let flooding = tokio::spawn(async move {
            loop {
                for _ in 0..64 {
                    let _ = flood.events.send(Event::Counts(Default::default()));
                }
                tokio::task::yield_now().await;
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        ask(&mut deaf, 2, Request::Counts).await;
        // The connection's task ends with the panic; the cut follows within FLUSH.
        tokio::time::sleep(FLUSH + Duration::from_millis(500)).await;
        flooding.abort();
        script.later_fail.store(true, Ordering::SeqCst);
        let _trigger = client(&name).await.expect("the waiting instance takes it");
        until("the outage is reported", || reports.lock().unwrap().len() == 1).await;
        script.later_fail.store(false, Ordering::SeqCst);
        let _again = client(&name)
            .await
            .expect("served again though the old client is still there");
        assert!(!run.is_finished());
        drop(deaf);
    }

    /// Whether the server ended the connection: the client's reads end (EOF or an error)
    /// once what was already sent is read.
    async fn is_cut(c: &mut Client) -> bool {
        let mut buf = vec![0u8; 64 * 1024];
        let reading = async {
            loop {
                if matches!(c.read(&mut buf).await, Ok(0) | Err(_)) {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), reading).await.is_ok()
    }

    /// The cut after a panic happens then, not when the pipe next fails: the pipe stays
    /// healthy here, and the subscribed client (whose events would keep the connection
    /// going) still finds its connection ended.
    #[tokio::test]
    async fn a_request_that_panics_cuts_its_connection_at_once() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake) = (scratch_name(), Fake::new());
        let (run, reports) = spawn_run(false, &name, &rx, &Script::default(), &fake, DRAIN);
        let mut c = client(&name).await.expect("served");
        ask(&mut c, 1, Request::Subscribe).await;
        assert_eq!(answer(&mut c).await, Some(1));
        ask(&mut c, 2, Request::Counts).await;
        assert!(is_cut(&mut c).await, "the connection is ended by the server");
        assert!(
            reports.lock().unwrap().is_empty() && !run.is_finished(),
            "the pipe itself is fine"
        );
        let _next = client(&name).await.expect("still served");
    }

    /// A frame longer than the limit: nothing after it can be told apart, the connection is
    /// ended at once, for a subscribed client (whose events would keep it going) as for any.
    #[tokio::test]
    async fn a_request_that_cannot_be_read_ends_the_connection_at_once() {
        use tokio::io::AsyncWriteExt;
        for subscribed in [true, false] {
            let (_tx, rx) = watch::channel(false);
            let (name, fake) = (scratch_name(), Fake::new());
            let (run, reports) = spawn_run(false, &name, &rx, &Script::default(), &fake, DRAIN);
            let mut c = client(&name).await.expect("served");
            if subscribed {
                ask(&mut c, 1, Request::Subscribe).await;
                assert_eq!(answer(&mut c).await, Some(1));
            }
            let too_long = (MAX_REQUEST as u32 + 1).to_le_bytes();
            c.write_all(&too_long).await.expect("the length is sent");
            assert!(is_cut(&mut c).await, "subscribed {subscribed}: ended by the server");
            assert!(
                reports.lock().unwrap().is_empty() && !run.is_finished(),
                "the pipe itself is fine"
            );
            let _next = client(&name).await.expect("still served");
        }
    }

    // ---- frames that cannot be sent ----

    /// The next frame, or a failed test (never an endless wait).
    async fn next_frame(c: &mut Client) -> ServerFrame {
        tokio::time::timeout(SOON, nlm_ipc::read_frame::<_, ServerFrame>(c))
            .await
            .expect("in time")
            .expect("a frame")
            .expect("the connection is open")
    }

    /// An answer over the frame limit: the client is told so, and its connection goes on.
    #[tokio::test]
    async fn an_answer_that_is_too_large_is_an_error_and_the_connection_goes_on() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake) = (scratch_name(), Fake::new());
        let (_run, _) = spawn_run(false, &name, &rx, &Script::default(), &fake, DRAIN);
        let mut c = client(&name).await.expect("served");
        ask(&mut c, 1, Request::UpsScan(nlm_ipc::MAX_FRAME.to_string())).await;
        match next_frame(&mut c).await {
            ServerFrame::Reply {
                id: 1,
                body: Response::Error { message, .. },
            } => assert!(message.len() < 200 && !message.contains("xx"), "{message}"),
            f => panic!("{}", format!("{f:?}").chars().take(200).collect::<String>()),
        }
        ask(&mut c, 2, Request::UpsScan("5".into())).await;
        assert!(matches!(
            next_frame(&mut c).await,
            ServerFrame::Reply { id: 2, body: Response::Names(n) } if n == ["xxxxx"]
        ));
    }

    /// An event over the frame limit is left out; the next one, and answers, still arrive.
    #[tokio::test]
    async fn an_event_that_is_too_large_is_left_out_and_the_connection_goes_on() {
        let (_tx, rx) = watch::channel(false);
        let (name, fake) = (scratch_name(), Fake::new());
        let (_run, _) = spawn_run(false, &name, &rx, &Script::default(), &fake, DRAIN);
        let mut c = client(&name).await.expect("served");
        ask(&mut c, 1, Request::Subscribe).await;
        assert_eq!(answer(&mut c).await, Some(1));
        let ups = |target: String| {
            Event::Ups(Box::new(nlm_core::ups::UpsStatus {
                target,
                ..Default::default()
            }))
        };
        fake.events.send(ups("x".repeat(nlm_ipc::MAX_FRAME))).unwrap();
        fake.events.send(ups("small".into())).unwrap();
        assert!(matches!(next_frame(&mut c).await, ServerFrame::Event(Event::Ups(u)) if u.target == "small"));
        ask(&mut c, 2, Request::ApplyRetention).await;
        assert_eq!(answer(&mut c).await, Some(2));
    }

    /// A write that fails ends the connection for the client too: it must not wait for an
    /// answer nobody will send.
    #[tokio::test]
    async fn a_write_that_fails_cuts_the_connection() {
        let (wr, rd) = tokio::io::duplex(8);
        drop(rd);
        let (frames, queue) = mpsc::channel::<ServerFrame>(4);
        let (_attempt, closed) = watch::channel(());
        let cut = Arc::new(AtomicBool::new(false));
        let cutting = cut.clone();
        let writer = tokio::spawn(write_frames(wr, queue, gone(closed), move || {
            cutting.store(true, Ordering::SeqCst)
        }));
        let body = Response::Ok;
        frames.send(ServerFrame::Reply { id: 1, body }).await.unwrap();
        tokio::time::timeout(SOON, writer).await.expect("it ends").unwrap();
        assert!(cut.load(Ordering::SeqCst));
    }
}
