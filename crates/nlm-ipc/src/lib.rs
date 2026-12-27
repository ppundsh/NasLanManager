//! IPC between `nlm-service` and its clients.
//!
//! Frames are a little-endian `u32` length followed by that many bytes of JSON. The client
//! sends [`ClientFrame`]s; the server answers each with a [`ServerFrame::Reply`] carrying the
//! same `id`, and pushes [`ServerFrame::Event`]s to clients that sent [`Request::Subscribe`].

#[cfg(windows)]
pub mod pipe;
pub mod protocol;

pub use protocol::*;

use nlm_core::notification::Notification;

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

/// What the notifications of one list may take of a frame.
pub const MAX_LIST: usize = 12 * 1024 * 1024;

/// How many bytes `value` takes in a frame.
fn json_len<T: Serialize + ?Sized>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut n = Count(0);
    // Plain data: neither the counter nor the types here can fail.
    let _ = serde_json::to_writer(&mut n, value);
    n.0
}

/// Makes a list fit [`MAX_LIST`] whatever was received. Every notification stays; when they
/// are too much together, the longest bodies are cut to one common length (short ones are
/// left alone) and marked: [`Notification::body_cut`], and an ellipsis for clients that do
/// not know the mark. The rest of a notification is limited when it is stored
/// (`NewNotification::clamp`), so 1000 of them, the most a list has, always leave room.
pub fn fit_list(list: &mut [Notification]) {
    /// What the mark, the ellipsis and the comma take.
    const MARK: usize = 32;
    let sizes: Vec<(usize, usize)> = list.iter().map(|n| (json_len(n), json_len(&*n.body))).collect();
    if sizes.iter().map(|(all, _)| all + 1).sum::<usize>() <= MAX_LIST {
        return;
    }
    let fixed: usize = sizes.iter().map(|(all, body)| all - body + MARK).sum();
    let mut room = MAX_LIST.saturating_sub(fixed);
    let mut bodies: Vec<usize> = sizes.iter().map(|(_, body)| *body).collect();
    bodies.sort_unstable();
    // The longest that all may have: what short bodies leave goes to the longer ones.
    let mut most = 0;
    for (i, body) in bodies.iter().enumerate() {
        most = room / (bodies.len() - i);
        if *body > most {
            break;
        }
        room -= body;
    }
    for (n, (_, body)) in list.iter_mut().zip(sizes) {
        if body > most {
            cut_body(&mut n.body, most);
            n.body_cut = true;
        }
    }
}

/// Cuts `body` so that it takes at most `max` bytes in a frame, without the ellipsis.
fn cut_body(body: &mut String, max: usize) {
    let mut len = 2; // The quotes.
    let end = body.char_indices().find(|(_, c)| {
        len += match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' => 6,
            c => c.len_utf8(),
        };
        len > max
    });
    if let Some((i, _)) = end {
        body.truncate(i);
        body.shrink_to_fit();
    }
    body.push('…');
}

/// Requests are small: the service reads at most this per frame (any local user can connect).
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

    /// A service that does not know a request (a client newer than it) reads nothing of it: the
    /// frame is an error, the connection is closed and the client is told so.
    #[tokio::test]
    async fn an_unknown_request_is_an_error_for_both_sides() {
        let (a, mut b) = tokio::io::duplex(1 << 10);
        let client = tokio::spawn(async move {
            let mut a = a;
            write_frame(
                &mut a,
                &serde_json::json!({"id": 1, "body": {"op": "from_the_future", "args": {}}}),
            )
            .await
            .unwrap();
            read_frame::<_, ServerFrame>(&mut a).await
        });
        let r: Result<Option<ClientFrame>, _> = read_request(&mut b, MAX_REQUEST).await;
        assert!(matches!(r, Err(IpcError::Json(_))));
        drop(b);
        // [`Client::call`] makes `Closed` of this.
        assert!(matches!(client.await.unwrap(), Ok(None)));
    }

    fn notification(id: i64, body: String) -> Notification {
        serde_json::from_value(serde_json::json!({
            "id": id, "received_at": 0, "source": "smtp", "origin": "nas", "severity": "info",
            "title": "t", "body": body, "tags": [], "folder": "inbox", "read": false,
            "pinned": false, "read_at": null, "archived_at": null, "dedupe_key": null,
        }))
        .unwrap()
    }

    #[test]
    fn a_list_that_fits_is_left_alone() {
        let mut list = vec![notification(1, "字".repeat(64 * 1024)), notification(2, "b".into())];
        let before = list.clone();
        fit_list(&mut list);
        assert_eq!(list, before);
        // As older clients and services know it.
        assert!(!serde_json::to_string(&list).unwrap().contains("body_cut"));
        fit_list(&mut []);
    }

    /// The largest list there can be, in every kind of text.
    #[test]
    fn the_largest_list_fits_and_says_what_was_cut() {
        for c in ["\"", "\n", "\u{1}", "a", "字", "\u{1F4BE}"] {
            let mut list: Vec<Notification> = (0..1000)
                .map(|id| {
                    let mut n = notification(id, c.repeat(if id % 10 == 0 { 100 } else { 8 * 1024 }));
                    n.title = "\u{1F4BE}".repeat(512);
                    n.origin = "\u{1F4BE}".repeat(255);
                    n.tags = vec!["\u{1F4BE}".repeat(64); 16];
                    n.dedupe_key = Some("\u{1}".repeat(512));
                    n
                })
                .collect();
            let whole = list[1].body.clone();
            fit_list(&mut list);
            assert!(json_len(&list) <= MAX_LIST, "{c:?}: {}", json_len(&list));
            assert_eq!(list.len(), 1000);
            assert!(
                !list[0].body_cut && list[0].body.chars().count() == 100,
                "{c:?}: a short one"
            );
            assert!(list[1].body_cut && list[1].body.ends_with('…'));
            assert!(whole.starts_with(list[1].body.trim_end_matches('…')));
            let back: Vec<Notification> = serde_json::from_str(&serde_json::to_string(&list[..2]).unwrap()).unwrap();
            assert_eq!(back, list[..2]);
        }
    }

    /// The room is used: few long bodies are cut only as far as needed.
    #[test]
    fn long_bodies_share_the_room() {
        let mut list: Vec<Notification> = (0..88).map(|i| notification(i, "字".repeat(64 * 1024))).collect();
        fit_list(&mut list);
        let len = json_len(&list);
        assert!(len <= MAX_LIST && len > MAX_LIST - 64 * 1024, "{len}");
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
