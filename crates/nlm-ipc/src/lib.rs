//! IPC between `nlm-service` and its clients.
//!
//! Frames are a little-endian `u32` length followed by that many bytes of JSON. The client
//! sends [`ClientFrame`]s; the server answers each with a [`ServerFrame::Reply`] carrying the
//! same `id`, and pushes [`ServerFrame::Event`]s to clients that sent [`Request::Subscribe`].

#[cfg(windows)]
pub mod pipe;
pub mod protocol;

pub use protocol::*;

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::VecDeque;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest accepted frame. A notification's raw payload is capped at 256 KiB, a page of
/// notifications at 1000 rows, so this is generous.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad frame: {0}")]
    Json(#[from] serde_json::Error),
    #[error("frame of {0} bytes exceeds the limit")]
    TooLarge(usize),
    #[error("connection closed")]
    Closed,
    #[error("service error ({code:?}): {message}")]
    Remote { code: ErrorCode, message: String },
    #[error("unexpected reply")]
    Unexpected,
}

pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, value: &T) -> Result<(), IpcError> {
    let body = serde_json::to_vec(value)?;
    if body.len() > MAX_FRAME {
        return Err(IpcError::TooLarge(body.len()));
    }
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(&body);
    w.write_all(&buf).await?;
    w.flush().await?;
    Ok(())
}

/// Requests are small: the service reads at most this per frame (any local user can connect,
/// docs/security-review.zh-TW.md M3).
pub const MAX_REQUEST: usize = 2 * 1024 * 1024;
/// A frame that has started must be complete within this.
pub const FRAME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The service side of [`read_frame`]: at most `max` bytes per frame, and the body must
/// follow its length within [`FRAME_TIMEOUT`] (an idle connection between frames is fine).
pub async fn read_request<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
    max: usize,
) -> Result<Option<T>, IpcError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(IpcError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    match tokio::time::timeout(FRAME_TIMEOUT, r.read_exact(&mut body)).await {
        Ok(r) => r?,
        Err(_) => {
            return Err(IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "frame too slow",
            )))
        }
    };
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Reads one frame. `Ok(None)` on a clean end of stream before a frame starts.
pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(r: &mut R) -> Result<Option<T>, IpcError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(IpcError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Request/response client over any byte stream. Events that arrive while waiting for a
/// reply are queued and returned by [`Client::take_events`].
pub struct Client<S> {
    stream: S,
    next_id: u64,
    events: VecDeque<Event>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Client<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            next_id: 1,
            events: VecDeque::new(),
        }
    }

    /// Sends a request and waits for its reply. A [`Response::Error`] becomes `Err`.
    pub async fn call(&mut self, body: Request) -> Result<Response, IpcError> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &ClientFrame { id, body }).await?;
        loop {
            match read_frame::<_, ServerFrame>(&mut self.stream)
                .await?
                .ok_or(IpcError::Closed)?
            {
                ServerFrame::Reply { id: rid, body } if rid == id => {
                    return match body {
                        Response::Error { code, message } => Err(IpcError::Remote { code, message }),
                        other => Ok(other),
                    };
                }
                ServerFrame::Reply { .. } => return Err(IpcError::Unexpected),
                ServerFrame::Event(e) => self.events.push_back(e),
            }
        }
    }

    /// Waits for the next pushed event (after [`Request::Subscribe`]).
    pub async fn next_event(&mut self) -> Result<Event, IpcError> {
        if let Some(e) = self.events.pop_front() {
            return Ok(e);
        }
        loop {
            match read_frame::<_, ServerFrame>(&mut self.stream)
                .await?
                .ok_or(IpcError::Closed)?
            {
                ServerFrame::Event(e) => return Ok(e),
                ServerFrame::Reply { .. } => continue,
            }
        }
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        self.events.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::notification::Counts;

    #[tokio::test]
    async fn roundtrip_and_events() {
        let (a, mut b) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(async move {
            let f: ClientFrame = read_frame(&mut b).await.unwrap().unwrap();
            assert!(matches!(f.body, Request::Counts));
            write_frame(
                &mut b,
                &ServerFrame::Event(Event::Counts(Counts {
                    inbox: 1,
                    unread: 1,
                    archived: 0,
                })),
            )
            .await
            .unwrap();
            let c = Counts {
                inbox: 2,
                unread: 1,
                archived: 3,
            };
            write_frame(
                &mut b,
                &ServerFrame::Reply {
                    id: f.id,
                    body: Response::Counts(c),
                },
            )
            .await
            .unwrap();
            let f: ClientFrame = read_frame(&mut b).await.unwrap().unwrap();
            write_frame(
                &mut b,
                &ServerFrame::Reply {
                    id: f.id,
                    body: Response::error(ErrorCode::Forbidden, "admin only"),
                },
            )
            .await
            .unwrap();
        });
        let mut c = Client::new(a);
        match c.call(Request::Counts).await.unwrap() {
            Response::Counts(n) => assert_eq!(n.archived, 3),
            r => panic!("{r:?}"),
        }
        assert_eq!(c.take_events().len(), 1);
        let err = c.call(Request::GetConfig).await.unwrap_err();
        assert!(matches!(
            err,
            IpcError::Remote {
                code: ErrorCode::Forbidden,
                ..
            }
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected() {
        let (mut a, mut b) = tokio::io::duplex(64);
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            a.write_all(&(u32::MAX).to_le_bytes()).await.unwrap();
        });
        let r: Result<Option<ClientFrame>, _> = read_frame(&mut b).await;
        assert!(matches!(r, Err(IpcError::TooLarge(_))));
    }

    #[test]
    fn admin_requests() {
        assert!(Request::SetConfig(Default::default()).requires_admin());
        assert!(!Request::Counts.requires_admin());
        let json = serde_json::to_string(&ClientFrame {
            id: 7,
            body: Request::SetRead {
                ids: vec![1, 2],
                read: true,
            },
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"id":7,"body":{"op":"set_read","args":{"ids":[1,2],"read":true}}}"#
        );
    }
}
