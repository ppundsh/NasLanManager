//! The forwarding queue: one row per (notification, channel), with retries. The message text
//! is kept in the row, so a notification deleted by retention can still be delivered.

use crate::{Result, Store, StoreError};
use nlm_core::forward::{ChannelStatus, Outgoing};
use rusqlite::{params, OptionalExtension};

pub(crate) const SCHEMA_V2: &str = "
CREATE TABLE IF NOT EXISTS deliveries (
    id              INTEGER PRIMARY KEY,
    notification_id INTEGER NOT NULL,
    channel         TEXT NOT NULL,
    payload         TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    next_at         INTEGER NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    state           INTEGER NOT NULL DEFAULT 0,
    last_error      TEXT,
    done_at         INTEGER
);
CREATE INDEX IF NOT EXISTS deliveries_due ON deliveries (state, next_at);
CREATE INDEX IF NOT EXISTS deliveries_channel ON deliveries (channel, state);
";

const PENDING: i64 = 0;
const SENT: i64 = 1;
const FAILED: i64 = 2;

/// Finished deliveries are kept this long (for the counts), then removed.
const KEEP_SECS: i64 = 30 * 86_400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub id: i64,
    pub channel: String,
    pub message: Outgoing,
    pub attempts: u32,
}

impl Store {
    pub fn enqueue_delivery(&self, channel: &str, message: &Outgoing, now: i64) -> Result<i64> {
        let payload = serde_json::to_string(message).map_err(|_| StoreError::Corrupt("payload"))?;
        self.conn().execute(
            "INSERT INTO deliveries (notification_id, channel, payload, created_at, next_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![message.id, channel, payload, now],
        )?;
        Ok(self.conn().last_insert_rowid())
    }

    /// Pending deliveries due at `now`, oldest first.
    pub fn due_deliveries(&self, now: i64, limit: u32) -> Result<Vec<Delivery>> {
        let mut st = self.conn().prepare(
            "SELECT id, channel, payload, attempts FROM deliveries WHERE state = ?1 AND next_at <= ?2 ORDER BY next_at, id LIMIT ?3",
        )?;
        let rows = st.query_map(params![PENDING, now, limit], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, u32>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, channel, payload, attempts) = row?;
            match serde_json::from_str(&payload) {
                Ok(message) => out.push(Delivery {
                    id,
                    channel,
                    message,
                    attempts,
                }),
                Err(_) => self.delivery_failed(id, "unreadable queue entry", now)?,
            }
        }
        Ok(out)
    }

    /// When the next pending delivery is due.
    pub fn next_delivery_at(&self) -> Result<Option<i64>> {
        Ok(self
            .conn()
            .query_row("SELECT min(next_at) FROM deliveries WHERE state = ?1", [PENDING], |r| {
                r.get(0)
            })
            .optional()?
            .flatten())
    }

    pub fn delivery_sent(&self, id: i64, now: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE deliveries SET state = ?1, attempts = attempts + 1, done_at = ?2, last_error = NULL WHERE id = ?3",
            params![SENT, now, id],
        )?;
        Ok(())
    }

    pub fn delivery_retry(&self, id: i64, next_at: i64, error: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE deliveries SET attempts = attempts + 1, next_at = ?1, last_error = ?2 WHERE id = ?3",
            params![next_at, error, id],
        )?;
        Ok(())
    }

    /// Postponed without counting an attempt (rate limit).
    pub fn delivery_defer(&self, id: i64, next_at: i64) -> Result<()> {
        self.conn()
            .execute("UPDATE deliveries SET next_at = ?1 WHERE id = ?2", params![next_at, id])?;
        Ok(())
    }

    pub fn delivery_failed(&self, id: i64, error: &str, now: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE deliveries SET state = ?1, attempts = attempts + 1, done_at = ?2, last_error = ?3 WHERE id = ?4",
            params![FAILED, now, error, id],
        )?;
        Ok(())
    }

    /// Failed deliveries (of one channel, or all) go back into the queue. Returns how many.
    pub fn retry_failed_deliveries(&self, channel: Option<&str>, now: i64) -> Result<u64> {
        let n = match channel {
            Some(c) => self.conn().execute(
                "UPDATE deliveries SET state = ?1, next_at = ?2, attempts = 0, done_at = NULL WHERE state = ?3 AND channel = ?4",
                params![PENDING, now, FAILED, c],
            )?,
            None => self.conn().execute(
                "UPDATE deliveries SET state = ?1, next_at = ?2, attempts = 0, done_at = NULL WHERE state = ?3",
                params![PENDING, now, FAILED],
            )?,
        };
        Ok(n as u64)
    }

    /// Pending deliveries of a channel that no longer exists fail; old finished ones go.
    pub fn tidy_deliveries(&self, channels: &[&str], now: i64) -> Result<()> {
        let mut st = self
            .conn()
            .prepare("SELECT DISTINCT channel FROM deliveries WHERE state = ?1")?;
        let pending: Vec<String> = st
            .query_map([PENDING], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for c in pending.iter().filter(|c| !channels.contains(&c.as_str())) {
            self.conn().execute(
                "UPDATE deliveries SET state = ?1, done_at = ?2, last_error = 'channel removed' WHERE state = ?3 AND channel = ?4",
                params![FAILED, now, PENDING, c],
            )?;
        }
        self.conn().execute(
            "DELETE FROM deliveries WHERE state != ?1 AND done_at < ?2",
            params![PENDING, now - KEEP_SECS],
        )?;
        Ok(())
    }

    /// Counts per channel (finished ones of the last 30 days).
    pub fn delivery_status(&self, channel: &str) -> Result<ChannelStatus> {
        let count = |state: i64| -> Result<u64> {
            Ok(self.conn().query_row(
                "SELECT count(*) FROM deliveries WHERE channel = ?1 AND state = ?2",
                params![channel, state],
                |r| r.get::<_, i64>(0),
            )? as u64)
        };
        let last_sent = self.conn().query_row(
            "SELECT max(done_at) FROM deliveries WHERE channel = ?1 AND state = ?2",
            params![channel, SENT],
            |r| r.get::<_, Option<i64>>(0),
        )?;
        let last_error = self
            .conn()
            .query_row(
                "SELECT last_error FROM deliveries WHERE channel = ?1 AND last_error IS NOT NULL ORDER BY coalesce(done_at, next_at) DESC, id DESC LIMIT 1",
                [channel],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        // An error older than the last success is history.
        let last_error_at = self.conn().query_row(
            "SELECT max(coalesce(done_at, created_at)) FROM deliveries WHERE channel = ?1 AND last_error IS NOT NULL",
            [channel],
            |r| r.get::<_, Option<i64>>(0),
        )?;
        let stale = matches!((last_sent, last_error_at), (Some(s), Some(e)) if s > e);
        Ok(ChannelStatus {
            id: channel.to_string(),
            pending: count(PENDING)?,
            sent: count(SENT)?,
            failed: count(FAILED)?,
            last_sent,
            last_error: if stale { None } else { last_error },
            secret_set: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::test_util::temp_dir;
    use crate::{Store, StoreKey};
    use nlm_core::forward::Outgoing;

    #[test]
    fn queue_lifecycle() {
        let tmp = temp_dir("deliveries");
        let s = Store::open(tmp.dir.join("t.db"), &StoreKey::generate().unwrap()).unwrap();
        let m = Outgoing::test(100);
        let a = s.enqueue_delivery("tg", &m, 100).unwrap();
        let b = s.enqueue_delivery("mail", &m, 100).unwrap();
        assert_eq!(s.next_delivery_at().unwrap(), Some(100));
        let due = s.due_deliveries(100, 10).unwrap();
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].message, m);
        s.delivery_sent(a, 101).unwrap();
        s.delivery_retry(b, 200, "timeout").unwrap();
        assert!(s.due_deliveries(150, 10).unwrap().is_empty());
        assert_eq!(s.due_deliveries(200, 10).unwrap()[0].attempts, 1);
        let st = s.delivery_status("mail").unwrap();
        assert_eq!((st.pending, st.last_error.as_deref()), (1, Some("timeout")));
        s.delivery_failed(b, "401 unauthorized", 201).unwrap();
        let st = s.delivery_status("mail").unwrap();
        assert_eq!((st.pending, st.failed), (0, 1));
        assert_eq!(s.retry_failed_deliveries(Some("mail"), 300).unwrap(), 1);
        assert_eq!(s.due_deliveries(300, 10).unwrap()[0].attempts, 0);
        let st = s.delivery_status("tg").unwrap();
        assert_eq!((st.sent, st.last_sent, st.last_error), (1, Some(101), None));
        // A removed channel's queue fails; old finished rows are removed.
        s.tidy_deliveries(&["tg"], 400).unwrap();
        assert_eq!(s.delivery_status("mail").unwrap().failed, 1);
        s.tidy_deliveries(&["tg"], 400 + 31 * 86_400).unwrap();
        assert_eq!(s.delivery_status("tg").unwrap().sent, 0);
        assert_eq!(s.next_delivery_at().unwrap(), None);
    }
}
