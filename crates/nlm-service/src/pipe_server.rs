//! Named-pipe server: one task per client connection.

use crate::app::App;
use log::{debug, info, warn};
use nlm_ipc::pipe::create_server;
use nlm_ipc::{read_request, write_frame, ClientFrame, Request, Response, ServerFrame, MAX_REQUEST};
use std::sync::Arc;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::watch;

/// Connections at once (any local user can connect; the control center uses a few).
const MAX_CLIENTS: usize = 64;

pub async fn serve(app: Arc<App>, name: String, mut shutdown: watch::Receiver<bool>) -> std::io::Result<()> {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CLIENTS));
    let mut server = create_server(&name, true)?;
    info!("listening on {name}");
    loop {
        tokio::select! {
            r = server.connect() => r?,
            _ = shutdown.changed() => return Ok(()),
        }
        let connected = server;
        server = create_server(&name, false)?;
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            warn!("too many pipe clients: one refused");
            drop(connected);
            continue;
        };
        let app = app.clone();
        tokio::spawn(async move {
            if let Err(e) = client(app, connected).await {
                debug!("client ended: {e}");
            }
            drop(permit);
        });
    }
}

async fn client(app: Arc<App>, pipe: NamedPipeServer) -> Result<(), nlm_ipc::IpcError> {
    // The client's elevation: from its own token, read by impersonation once its first
    // message has arrived (not from its process id, which could be reused, L7).
    let raw = {
        use std::os::windows::io::AsRawHandle;
        pipe.as_raw_handle() as isize
    };
    let mut elevated: Option<bool> = None;
    // For grants: the peer and when it started (a reused id is another process).
    let peer = nlm_ipc::pipe::client_pid(&pipe).and_then(|p| Some((p, nlm_ipc::pipe::process_started(p)?)));
    let (mut rd, mut wr) = tokio::io::split(pipe);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<ServerFrame>(64);

    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if write_frame(&mut wr, &frame).await.is_err() {
                break;
            }
        }
    });

    let mut subscribed = false;
    while let Some(frame) = read_request::<_, ClientFrame>(&mut rd, MAX_REQUEST).await? {
        if matches!(frame.body, Request::Subscribe) && !subscribed {
            subscribed = true;
            let mut events = app.subscribe();
            let tx = out_tx.clone();
            tokio::spawn(async move {
                loop {
                    match events.recv().await {
                        Ok(e) => {
                            if tx.send(ServerFrame::Event(e)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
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
        let body = app.handle(frame.body, allowed).await;
        if out_tx.send(ServerFrame::Reply { id: frame.id, body }).await.is_err() {
            break;
        }
    }
    drop(out_tx);
    writer.abort();
    Ok(())
}
