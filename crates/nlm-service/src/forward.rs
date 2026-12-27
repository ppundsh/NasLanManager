//! Forwarding (M5): the rules run when a notification is stored ([`App::ingest`]); what they
//! forward goes into the delivery queue in the store, and this worker sends it, with retries
//! (backoff up to about a day), a per-channel rate limit, and permanent failures (bad token,
//! unknown chat…) recorded at once.

use crate::app::App;
use crate::httpc::{self, SendError};
use crate::now;
use log::{info, warn};
use nlm_core::config::AppConfig;
use nlm_core::forward::{secret_name, Channel, ChannelKind, ForwardConfig, ForwardStatus, LocalTime, Outgoing};
use nlm_core::notification::Severity;
use nlm_ipc::Event;
use nlm_store::Store;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Notify};

const TIMEOUT: Duration = Duration::from_secs(30);
/// Seconds before each retry; after the last one the delivery fails.
const BACKOFF: [i64; 8] = [30, 120, 600, 1800, 3600, 7200, 14_400, 28_800];
const PER_MINUTE: u32 = 20;
const BATCH: u32 = 20;
/// Seconds until a channel without its secret is looked at again.
const HOLD: i64 = 60;
/// Why nothing is sent, for the status, the answer to a test and the log.
const ENTER_AGAIN: &str =
    "the password / token of this channel is missing or cannot be read: enter it again; messages wait until then";
const IDLE: Duration = Duration::from_secs(30);

/// Local weekday and minute (rule time windows).
pub fn local_now() -> LocalTime {
    local_time(crate::now(), utc_offset())
}

/// The weekday (Monday = 0) and minute of the day at unix time `t`, `offset` seconds east
/// of UTC.
pub fn local_time(t: i64, offset: i64) -> LocalTime {
    let local = t + offset;
    let days = local.div_euclid(86_400);
    LocalTime {
        // 1970-01-01 was a Thursday.
        weekday: (days + 3).rem_euclid(7) as u8,
        minute: (local.rem_euclid(86_400) / 60) as u16,
    }
}

/// Seconds east of UTC for the local time zone now (daylight saving included).
#[cfg(windows)]
pub fn utc_offset() -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    // SAFETY: a zeroed plain-data struct and a valid out pointer.
    let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    // TIME_ZONE_ID_DAYLIGHT = 2.
    let bias = tz.Bias + if id == 2 { tz.DaylightBias } else { tz.StandardBias };
    -(bias as i64) * 60
}

/// Development builds off Windows: UTC.
#[cfg(not(windows))]
pub fn utc_offset() -> i64 {
    0
}

#[derive(Clone, Default)]
pub struct ForwardHandle {
    nudge: Arc<Notify>,
    status: Arc<Mutex<ForwardStatus>>,
}

impl ForwardHandle {
    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    pub fn status(&self) -> ForwardStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// Counts per channel from the store, with whether each secret is stored. What a channel that
/// waits for its secret needs is shown as its last error, but not stored as one. Not in the
/// middle of a change of the settings, when secrets are missing for a moment.
pub async fn read_status(app: &App) -> ForwardStatus {
    app.with_store(status_of).await
}

fn status_of(cfg: &AppConfig, store: &Store) -> ForwardStatus {
    let list = cfg
        .forward
        .channels
        .iter()
        .map(|c| {
            let mut s = store.delivery_status(&c.id).unwrap_or_default();
            s.id = c.id.clone();
            s.secret_set = store
                .get_secret(&secret_name(&c.id))
                .ok()
                .flatten()
                .is_some_and(|v| !v.is_empty());
            if stored_secret(store, &c.id).is_none() {
                s.last_error = Some(ENTER_AGAIN.into());
            }
            s
        })
        .collect();
    ForwardStatus { channels: list }
}

async fn refresh(app: &App, h: &ForwardHandle) {
    let st = read_status(app).await;
    let changed = {
        let mut cur = h.status.lock().unwrap_or_else(|p| p.into_inner());
        let changed = *cur != st;
        *cur = st.clone();
        changed
    };
    if changed {
        let _ = app.event_sender().send(Event::Forward(st));
    }
}

pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) -> ForwardHandle {
    let h = ForwardHandle::default();
    let handle = h.clone();
    tokio::spawn(async move {
        let mut rate: HashMap<String, (i64, u32)> = HashMap::new();
        // Channels held back, as logged.
        let mut held: HashSet<String> = HashSet::new();
        let mut last_tidy = 0;
        loop {
            let cfg = app.config().await.forward;
            let t = now();
            if t - last_tidy > 3600 {
                let ids: Vec<&str> = cfg.channels.iter().map(|c| c.id.as_str()).collect();
                if let Err(e) = app.store().tidy_deliveries(&ids, t) {
                    warn!("forward: tidying the queue failed: {e}");
                }
                last_tidy = t;
            }
            let due = app.store().due_deliveries(t, BATCH).unwrap_or_else(|e| {
                warn!("forward: reading the queue failed: {e}");
                Vec::new()
            });
            for d in due {
                let t = now();
                let store_err = |e| warn!("forward: updating the queue failed: {e}");
                // As it is now: the settings may have changed while the last one was sent.
                let Some((ch, secret)) = access(&app, &d.channel).await.filter(|(c, _)| c.enabled) else {
                    let _ = app
                        .store()
                        .delivery_failed(d.id, "channel removed or turned off", t)
                        .map_err(store_err);
                    continue;
                };
                // Not an attempt: the message is sent once the secret is there.
                let Some(secret) = secret else {
                    if held.insert(ch.id.clone()) {
                        warn!("forward: {} is held back: {ENTER_AGAIN}", ch.id);
                    }
                    let _ = app.store().delivery_defer(d.id, t + HOLD).map_err(store_err);
                    continue;
                };
                held.remove(&ch.id);
                let r = rate.entry(ch.id.clone()).or_insert((t / 60, 0));
                if r.0 != t / 60 {
                    *r = (t / 60, 0);
                }
                if r.1 >= PER_MINUTE {
                    let _ = app.store().delivery_defer(d.id, (t / 60 + 1) * 60).map_err(store_err);
                    continue;
                }
                r.1 += 1;
                let result = send(&ch, &secret, &d.message, t).await;
                let t = now();
                let res = match result {
                    Ok(()) => {
                        info!("forward: sent #{} to {}", d.message.id, ch.id);
                        app.store().delivery_sent(d.id, t)
                    }
                    Err(e) if e.permanent || d.attempts as usize + 1 >= BACKOFF.len() => {
                        warn!("forward: #{} to {} failed: {}", d.message.id, ch.id, e.message);
                        app.store().delivery_failed(d.id, &e.message, t)
                    }
                    Err(e) => {
                        let wait = BACKOFF[d.attempts as usize];
                        info!(
                            "forward: #{} to {}: {} (retry in {wait}s)",
                            d.message.id, ch.id, e.message
                        );
                        app.store().delivery_retry(d.id, t + wait, &e.message)
                    }
                };
                let _ = res.map_err(store_err);
            }
            refresh(&app, &h).await;
            let next = app.store().next_delivery_at().ok().flatten();
            let wait = match next {
                Some(at) => Duration::from_secs((at - now()).clamp(0, IDLE.as_secs() as i64) as u64),
                None => IDLE,
            };
            tokio::select! {
                _ = tokio::time::sleep(wait.max(Duration::from_millis(200))) => {}
                _ = h.nudge.notified() => {}
                _ = stop.changed() => break,
            }
        }
    });
    handle
}

/// Stored while the channel waits for its secret: the former one was deleted, the new one is
/// not stored yet, or could not be (`App::apply_config`). No channel id has a dot, so this is
/// never the name of a secret.
pub(crate) fn waiting_name(channel_id: &str) -> String {
    format!("state.forward.waiting.{channel_id}")
}

/// Empty: the channel has no secret. None: it waits for it, or it cannot be read.
fn stored_secret(store: &Store, id: &str) -> Option<String> {
    match crate::app::read_secret(store, &secret_name(id)) {
        Ok(Some(v)) if !v.is_empty() => Some(String::from_utf8_lossy(&v).into_owned()),
        Ok(_) => matches!(store.get_secret(&waiting_name(id)), Ok(None)).then(String::new),
        Err(_) => None,
    }
}

/// A saved channel with its secret, of one configuration. Without the secret (None), nothing
/// may be sent: see [`stored_secret`].
pub(crate) async fn access(app: &App, id: &str) -> Option<(Channel, Option<String>)> {
    app.with_store(|cfg, store| Some((cfg.forward.channel(id)?.clone(), stored_secret(store, id))))
        .await
}

/// Sends a test message through a saved channel right away (not queued).
pub async fn test(app: &App, id: &str) -> Result<(), String> {
    let (ch, secret) = access(app, id).await.ok_or_else(|| format!("no channel {id}"))?;
    let secret = secret.ok_or(ENTER_AGAIN)?;
    send(&ch, &secret, &Outgoing::test(now()), now())
        .await
        .map_err(|e| e.message)
}

/// A test message through `ch` as edited in the control center.
pub async fn test_draft(app: &App, ch: &Channel, typed: Option<String>) -> Result<(), String> {
    let probe = ForwardConfig {
        channels: vec![ch.clone()],
        ..Default::default()
    };
    if let Some(e) = probe.issues().into_iter().next() {
        return Err(e);
    }
    let secret = match typed {
        Some(s) if s.contains(['\r', '\n']) || s.len() > 2048 => return Err("invalid secret".into()),
        Some(s) => s,
        None => {
            // The stored secret only for the saved destination (F1 rule).
            match access(app, &ch.id).await {
                Some((saved, secret)) if saved.kind == ch.kind => secret.ok_or(ENTER_AGAIN)?,
                _ if ch.kind.secret_required() => {
                    return Err("type the password / token to test this destination".into());
                }
                _ => String::new(),
            }
        }
    };
    send(ch, &secret, &Outgoing::test(now()), now())
        .await
        .map_err(|e| e.message)
}

fn ntfy_priority(s: Severity) -> u8 {
    match s {
        Severity::Debug => 1,
        Severity::Info => 2,
        Severity::Notice => 3,
        Severity::Warning => 4,
        Severity::Error | Severity::Critical => 5,
    }
}

fn need(secret: &str, what: &str) -> Result<(), SendError> {
    if secret.trim().is_empty() {
        Err(SendError::permanent(format!("{what} is not set")))
    } else {
        Ok(())
    }
}

async fn post_json(url: &str, body: &serde_json::Value, bearer: Option<&str>, what: &str) -> Result<(), SendError> {
    let mut headers = vec![("Content-Type", "application/json".to_string())];
    if let Some(b) = bearer.filter(|b| !b.is_empty()) {
        headers.push(("Authorization", format!("Bearer {b}")));
    }
    let r = httpc::request("POST", url, &headers, body.to_string().as_bytes(), true, TIMEOUT)
        .await
        .map_err(|e| SendError {
            permanent: e.permanent,
            message: format!("{what}: {}", e.message),
        })?;
    httpc::check(&r, what)
}

pub async fn send(ch: &Channel, secret: &str, m: &Outgoing, now: i64) -> Result<(), SendError> {
    match &ch.kind {
        ChannelKind::Email {
            host,
            port,
            security,
            username,
            from,
            to,
            verify_tls,
        } => {
            if !username.is_empty() {
                need(secret, "the mail password")?;
            }
            let t = crate::smtpc::Target {
                host,
                port: *port,
                security: *security,
                username,
                password: secret,
                verify_tls: *verify_tls,
                from,
                to,
            };
            crate::smtpc::send(&t, &m.subject(), &m.text(100_000), now, &format!("nlm.{}.{now}", m.id)).await
        }
        ChannelKind::Telegram { chat_id } => {
            need(secret, "the bot token")?;
            if !secret
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == ':' || c == '_' || c == '-')
            {
                return Err(SendError::permanent("the bot token has invalid characters"));
            }
            // The token is in the URL: errors never include the URL.
            let url = format!("https://api.telegram.org/bot{secret}/sendMessage");
            let chat: serde_json::Value = match chat_id.parse::<i64>() {
                Ok(n) => json!(n),
                Err(_) => json!(chat_id),
            };
            let body = json!({ "chat_id": chat, "text": m.chat(4000), "disable_web_page_preview": true });
            post_json(&url, &body, None, "Telegram").await
        }
        ChannelKind::Discord {} => {
            need(secret, "the webhook URL")?;
            let u = httpc::parse_url(secret.trim())?;
            let host_ok = matches!(
                u.host.as_str(),
                "discord.com" | "discordapp.com" | "ptb.discord.com" | "canary.discord.com"
            );
            if !u.tls || !host_ok || !u.path.starts_with("/api/webhooks/") {
                return Err(SendError::permanent("not a Discord webhook URL"));
            }
            // No @everyone / role pings from forwarded text.
            let body = json!({
                "content": m.chat(1900),
                "username": "NasLanManager",
                "allowed_mentions": { "parse": [] },
            });
            post_json(secret.trim(), &body, None, "Discord").await
        }
        ChannelKind::Ntfy { server, topic } => {
            let base = server.trim_end_matches('/');
            let body = json!({
                "topic": topic,
                "title": m.subject(),
                "message": m.text(4000),
                "priority": ntfy_priority(m.severity),
                "tags": [m.severity_label().to_lowercase()],
            });
            post_json(&format!("{base}/"), &body, Some(secret), "ntfy").await
        }
        ChannelKind::Pushover { user_key } => {
            need(secret, "the application token")?;
            let priority = match m.severity {
                Severity::Error | Severity::Critical => 1,
                Severity::Warning => 0,
                _ => -1,
            };
            let title: String = m.subject().chars().take(250).collect();
            let body = json!({
                "token": secret,
                "user": user_key,
                "title": title,
                "message": m.text(1024),
                "priority": priority,
            });
            post_json("https://api.pushover.net/1/messages.json", &body, None, "Pushover").await
        }
        ChannelKind::Webhook { url } => {
            let body = json!({
                "id": m.id,
                "received_at": m.received_at,
                "source": m.source,
                "origin": m.origin,
                "severity": m.severity,
                "title": m.title,
                "subject": m.subject(),
                "message": m.body,
                "tags": m.tags,
            });
            post_json(url, &body, Some(secret), "Webhook").await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::notification::{NewNotification, Source};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn local_weekday_and_minute() {
        // 2026-12-13 (a Sunday) 09:38 UTC = 17:38 in Taipei (UTC+8).
        let t = 1_797_154_680;
        let utc = local_time(t, 0);
        assert_eq!((utc.weekday, utc.minute), (6, 9 * 60 + 38));
        let taipei = local_time(t, 8 * 3600);
        assert_eq!((taipei.weekday, taipei.minute), (6, 17 * 60 + 38));
        // West of UTC across midnight: still Saturday there.
        let ny = local_time(1_797_120_000, -5 * 3600);
        assert_eq!(ny.weekday, 5);
        // The epoch was a Thursday.
        assert_eq!(local_time(0, 0).weekday, 3);
    }

    /// A local HTTP endpoint that records request bodies and answers `status`.
    async fn endpoint(status: u16) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 16384];
                let mut got = Vec::new();
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len: usize = text
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if got.len() >= i + 4 + len {
                            s2.lock().unwrap().push(text[i + 4..].to_string());
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let _ = s
                    .write_all(format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\n\r\n").as_bytes())
                    .await;
            }
        });
        (url, seen)
    }

    #[tokio::test]
    async fn rules_queue_and_delivery() {
        use nlm_core::forward::*;
        let dir = std::env::temp_dir().join(format!("nlm-forward-{}-{}", std::process::id(), now()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = crate::keyfile::load_or_create(&crate::paths::key_path(&dir)).unwrap();
        let app = App::open(&dir, &key).await.unwrap();
        let (ok_url, seen) = endpoint(200).await;
        let (bad_url, _) = endpoint(401).await;
        let (busy_url, _) = endpoint(503).await;
        let hook = |id: &str, url: &str| Channel {
            id: id.into(),
            name: id.into(),
            enabled: true,
            kind: ChannelKind::Webhook { url: url.into() },
        };
        let mut cfg = app.config().await;
        cfg.forward = ForwardConfig {
            channels: vec![hook("ok", &ok_url), hook("bad", &bad_url), hook("busy", &busy_url)],
            rules: vec![
                Rule {
                    id: "quiet-backup".into(),
                    name: "backup".into(),
                    enabled: true,
                    when: Match {
                        keywords: vec!["backup".into()],
                        min_severity: Severity::Debug,
                        ..Default::default()
                    },
                    then: Actions {
                        toast: false,
                        archive: true,
                        stop: true,
                        ..Default::default()
                    },
                },
                Rule {
                    id: "errors".into(),
                    name: "errors".into(),
                    enabled: true,
                    when: Match {
                        min_severity: Severity::Error,
                        ..Default::default()
                    },
                    then: Actions {
                        forward: vec!["ok".into(), "bad".into(), "busy".into()],
                        ..Default::default()
                    },
                },
            ],
        };
        let r = app.handle(nlm_ipc::Request::SetConfig(cfg), true).await;
        assert!(matches!(r, nlm_ipc::Response::Ok), "{r:?}");
        let (_tx, rx) = watch::channel(false);
        let h = start(app.clone(), rx);
        app.attach_forward(h.clone());
        let new = |title: &str, sev| NewNotification {
            source: Source::Smtp,
            origin: "nas".into(),
            severity: sev,
            title: title.into(),
            body: "b".into(),
            tags: vec![],
            raw: None,
            dedupe_key: Some(title.into()),
            received_at: now(),
        };
        let id = app.ingest(new("RAID degraded", Severity::Error)).await.unwrap().id();
        // A repeat within the dedupe window is not forwarded again.
        app.ingest(new("RAID degraded", Severity::Error)).await.unwrap();
        let quiet = app.ingest(new("Backup finished", Severity::Error)).await.unwrap().id();
        for _ in 0..100 {
            let st = h.status();
            let get = |i: &str| st.channels.iter().find(|c| c.id == i).cloned().unwrap_or_default();
            if get("ok").sent == 1
                && get("bad").failed == 1
                && get("busy").pending == 1
                && get("busy").last_error.is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let st = h.status();
        let get = |i: &str| st.channels.iter().find(|c| c.id == i).cloned().unwrap();
        assert_eq!((get("ok").sent, get("ok").pending), (1, 0), "{st:?}");
        assert_eq!(get("bad").failed, 1, "401 is permanent");
        assert!(get("bad").last_error.unwrap().contains("HTTP 401"));
        assert_eq!(get("busy").pending, 1, "503 is retried later");
        let body: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0]).unwrap();
        assert_eq!(
            (body["id"].as_i64(), body["severity"].as_str()),
            (Some(id), Some("error"))
        );
        // The quiet rule: archived, tagged so the control center shows no toast, not forwarded.
        let n = app.store().get_notification(quiet).unwrap().unwrap();
        assert_eq!(n.folder, nlm_core::notification::Folder::Archived);
        assert!(n.tags.contains(&QUIET_TAG.to_string()));
        assert_eq!(seen.lock().unwrap().len(), 1);
        // Test messages bypass the queue.
        test(&app, "ok").await.unwrap();
        assert!(test(&app, "bad").await.unwrap_err().contains("401"));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
