//! Notification center storage: insert (with de-duplication), query, read / pin / archive /
//! delete, and the retention policy.

use crate::{Result, Store, StoreError};
use nlm_core::config::RetentionPolicy;
use nlm_core::notification::{
    Counts, Folder, InsertOutcome, NewNotification, Notification, Query, RetentionReport, Severity, Source,
    MAX_KEY_BYTES,
};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, OptionalExtension, Row};

pub(crate) const SCHEMA_V1: &str = "
CREATE TABLE IF NOT EXISTS notifications (
    id           INTEGER PRIMARY KEY,
    received_at  INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    repeat_count INTEGER NOT NULL DEFAULT 1,
    source       TEXT NOT NULL,
    origin       TEXT NOT NULL,
    severity     INTEGER NOT NULL,
    title        TEXT NOT NULL,
    body         TEXT NOT NULL,
    tags         TEXT NOT NULL,
    raw          BLOB,
    folder       INTEGER NOT NULL DEFAULT 0,
    is_read      INTEGER NOT NULL DEFAULT 0,
    pinned       INTEGER NOT NULL DEFAULT 0,
    read_at      INTEGER,
    archived_at  INTEGER,
    dedupe_key   TEXT
);
CREATE INDEX IF NOT EXISTS notif_folder_id ON notifications (folder, id);
CREATE INDEX IF NOT EXISTS notif_dedupe ON notifications (dedupe_key, last_seen_at);
CREATE INDEX IF NOT EXISTS notif_read_at ON notifications (read_at);
CREATE INDEX IF NOT EXISTS notif_archived_at ON notifications (archived_at);
";

const COLUMNS: &str =
    "id, received_at, source, origin, severity, title, body, tags, folder, is_read, pinned, read_at, archived_at, dedupe_key";

const DAY: i64 = 86_400;

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn row_to_notification(r: &Row<'_>) -> rusqlite::Result<std::result::Result<Notification, StoreError>> {
    let source: String = r.get(2)?;
    let tags: String = r.get(7)?;
    let Some(source) = Source::parse(&source) else {
        return Ok(Err(StoreError::Corrupt("source")));
    };
    Ok(Ok(Notification {
        id: r.get(0)?,
        received_at: r.get(1)?,
        source,
        origin: r.get(3)?,
        severity: Severity::from_i64(r.get(4)?),
        title: r.get(5)?,
        body: r.get(6)?,
        body_cut: false,
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        folder: Folder::from_i64(r.get(8)?),
        read: r.get::<_, i64>(9)? != 0,
        pinned: r.get::<_, i64>(10)? != 0,
        read_at: r.get(11)?,
        archived_at: r.get(12)?,
        // Stored by an older version without a limit; nothing outside needs such a key.
        dedupe_key: r.get::<_, Option<String>>(13)?.filter(|k| k.len() <= MAX_KEY_BYTES),
    }))
}

impl Store {
    /// Stores a notification. If `dedupe_window_secs > 0` and a row with the same
    /// `dedupe_key` was seen within the window, that row is bumped instead.
    pub fn insert_notification(&self, n: NewNotification, dedupe_window_secs: i64) -> Result<InsertOutcome> {
        let n = n.clamp();
        let tx = self.conn().unchecked_transaction()?;
        if let (Some(key), true) = (&n.dedupe_key, dedupe_window_secs > 0) {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM notifications WHERE dedupe_key = ?1 AND last_seen_at >= ?2 ORDER BY id DESC LIMIT 1",
                    params![key, n.received_at - dedupe_window_secs],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                tx.execute(
                    "UPDATE notifications SET last_seen_at = ?1, repeat_count = repeat_count + 1,
                     is_read = 0, read_at = NULL, folder = 0, archived_at = NULL WHERE id = ?2",
                    params![n.received_at, id],
                )?;
                tx.commit()?;
                return Ok(InsertOutcome::Merged(id));
            }
        }
        let tags = serde_json::to_string(&n.tags).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "INSERT INTO notifications (received_at, last_seen_at, source, origin, severity, title, body, tags, raw, dedupe_key)
             VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                n.received_at,
                n.source.as_str(),
                n.origin,
                n.severity.as_i64(),
                n.title,
                n.body,
                tags,
                n.raw,
                n.dedupe_key
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(InsertOutcome::Inserted(id))
    }

    pub fn get_notification(&self, id: i64) -> Result<Option<Notification>> {
        let r = self
            .conn()
            .query_row(
                &format!("SELECT {COLUMNS} FROM notifications WHERE id = ?1"),
                [id],
                row_to_notification,
            )
            .optional()?;
        r.transpose()
    }

    /// The original payload (e.g. the full e-mail) of one notification.
    pub fn get_raw(&self, id: i64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn()
            .query_row("SELECT raw FROM notifications WHERE id = ?1", [id], |r| {
                r.get::<_, Option<Vec<u8>>>(0)
            })
            .optional()?
            .flatten())
    }

    pub fn list_notifications(&self, q: &Query) -> Result<Vec<Notification>> {
        let mut sql = format!("SELECT {COLUMNS} FROM notifications WHERE 1 = 1");
        let mut p: Vec<Value> = Vec::new();
        let mut arg = |sql: &mut String, frag: &str, v: Value| {
            p.push(v);
            sql.push_str(&frag.replace('?', &format!("?{}", p.len())));
        };
        if let Some(f) = q.folder {
            arg(&mut sql, " AND folder = ?", Value::Integer(f.as_i64()));
        }
        if q.unread_only {
            sql.push_str(" AND is_read = 0");
        }
        if q.pinned_only {
            sql.push_str(" AND pinned = 1");
        }
        if let Some(s) = q.min_severity {
            arg(&mut sql, " AND severity >= ?", Value::Integer(s.as_i64()));
        }
        if !q.sources.is_empty() {
            sql.push_str(" AND source IN (");
            for (i, s) in q.sources.iter().enumerate() {
                if i > 0 {
                    sql.push(',');
                }
                arg(&mut sql, "?", Value::Text(s.as_str().into()));
            }
            sql.push(')');
        }
        if let Some(t) = q.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            let pat = format!("%{}%", escape_like(&t.to_lowercase()));
            arg(
                &mut sql,
                " AND (lower(title) LIKE ? ESCAPE '\\'",
                Value::Text(pat.clone()),
            );
            arg(&mut sql, " OR lower(body) LIKE ? ESCAPE '\\')", Value::Text(pat));
        }
        if let Some(s) = q.since {
            arg(&mut sql, " AND received_at >= ?", Value::Integer(s));
        }
        if let Some(u) = q.until {
            arg(&mut sql, " AND received_at < ?", Value::Integer(u));
        }
        if let Some(b) = q.before_id {
            arg(&mut sql, " AND id < ?", Value::Integer(b));
        }
        if q.unread_first {
            sql.push_str(" ORDER BY is_read ASC, id DESC");
        } else {
            sql.push_str(" ORDER BY id DESC");
        }
        arg(&mut sql, " LIMIT ?", Value::Integer(q.limit.clamp(1, 1000) as i64));
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(p), row_to_notification)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    pub fn counts(&self) -> Result<Counts> {
        Ok(self.conn().query_row(
            "SELECT
                 coalesce(sum(folder = 0), 0),
                 coalesce(sum(folder = 0 AND is_read = 0), 0),
                 coalesce(sum(folder = 1), 0)
             FROM notifications",
            [],
            |r| {
                Ok(Counts {
                    inbox: r.get(0)?,
                    unread: r.get(1)?,
                    archived: r.get(2)?,
                })
            },
        )?)
    }

    fn for_each_id(&self, ids: &[i64], sql: &str, extra: &[Value]) -> Result<u64> {
        let tx = self.conn().unchecked_transaction()?;
        let mut n = 0;
        {
            let mut stmt = tx.prepare(sql)?;
            for id in ids {
                let mut p: Vec<Value> = extra.to_vec();
                p.push(Value::Integer(*id));
                n += stmt.execute(params_from_iter(p))? as u64;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn set_read(&self, ids: &[i64], read: bool, now: i64) -> Result<u64> {
        if read {
            self.for_each_id(
                ids,
                "UPDATE notifications SET is_read = 1, read_at = coalesce(read_at, ?1) WHERE id = ?2",
                &[Value::Integer(now)],
            )
        } else {
            self.for_each_id(
                ids,
                "UPDATE notifications SET is_read = 0, read_at = NULL WHERE id = ?1",
                &[],
            )
        }
    }

    pub fn mark_all_read(&self, now: i64) -> Result<u64> {
        Ok(self.conn().execute(
            "UPDATE notifications SET is_read = 1, read_at = ?1 WHERE folder = 0 AND is_read = 0",
            [now],
        )? as u64)
    }

    pub fn set_pinned(&self, ids: &[i64], pinned: bool) -> Result<u64> {
        self.for_each_id(
            ids,
            "UPDATE notifications SET pinned = ?1 WHERE id = ?2",
            &[Value::Integer(pinned as i64)],
        )
    }

    pub fn archive(&self, ids: &[i64], now: i64) -> Result<u64> {
        self.for_each_id(
            ids,
            "UPDATE notifications SET folder = 1, archived_at = ?1 WHERE id = ?2 AND folder = 0",
            &[Value::Integer(now)],
        )
    }

    pub fn unarchive(&self, ids: &[i64]) -> Result<u64> {
        self.for_each_id(
            ids,
            "UPDATE notifications SET folder = 0, archived_at = NULL WHERE id = ?1",
            &[],
        )
    }

    /// Ids of every notification matching `q` (its limit and paging ignored), newest first.
    pub fn matching_ids(&self, q: &Query) -> Result<Vec<i64>> {
        let mut q = q.clone();
        q.limit = 1000;
        q.before_id = None;
        // Paging by id needs plain newest-first order.
        q.unread_first = false;
        let mut out = Vec::new();
        loop {
            let page = self.list_notifications(&q)?;
            let Some(last) = page.last().map(|n| n.id) else { break };
            out.extend(page.iter().map(|n| n.id));
            if page.len() < 1000 {
                break;
            }
            q.before_id = Some(last);
        }
        Ok(out)
    }

    /// Archives every inbox notification matching `q`.
    pub fn archive_matching(&self, q: &Query, now: i64) -> Result<u64> {
        let ids = self.matching_ids(q)?;
        self.archive(&ids, now)
    }

    /// Deletes every notification matching `q`, except pinned ones.
    pub fn delete_matching(&self, q: &Query) -> Result<u64> {
        let ids = self.matching_ids(q)?;
        self.for_each_id(&ids, "DELETE FROM notifications WHERE id = ?1 AND pinned = 0", &[])
    }

    pub fn delete(&self, ids: &[i64]) -> Result<u64> {
        self.for_each_id(ids, "DELETE FROM notifications WHERE id = ?1", &[])
    }

    /// Applies the retention policy: archive read items, delete old archived items, then
    /// enforce the total cap. Pinned items are never touched.
    pub fn apply_retention(&self, policy: &RetentionPolicy, now: i64) -> Result<RetentionReport> {
        let mut report = RetentionReport::default();
        let tx = self.conn().unchecked_transaction()?;
        if let Some(days) = policy.archive_read_after_days {
            report.archived += tx.execute(
                "UPDATE notifications SET folder = 1, archived_at = ?1
                 WHERE folder = 0 AND is_read = 1 AND pinned = 0 AND read_at IS NOT NULL AND read_at <= ?2",
                params![now, now - days as i64 * DAY],
            )? as u64;
        }
        if let Some(days) = policy.delete_archived_after_days {
            report.deleted += tx.execute(
                "DELETE FROM notifications WHERE folder = 1 AND pinned = 0 AND archived_at IS NOT NULL AND archived_at <= ?1",
                [now - days as i64 * DAY],
            )? as u64;
        }
        if let Some(max) = policy.max_notifications {
            let total: i64 = tx.query_row("SELECT count(*) FROM notifications", [], |r| r.get(0))?;
            let mut excess = total - max as i64;
            // Oldest archived first, then oldest read inbox items. Unread and pinned stay.
            for filter in ["folder = 1 AND pinned = 0", "folder = 0 AND is_read = 1 AND pinned = 0"] {
                if excess <= 0 {
                    break;
                }
                let n = tx.execute(
                    &format!(
                        "DELETE FROM notifications WHERE id IN (SELECT id FROM notifications WHERE {filter} ORDER BY id ASC LIMIT ?1)"
                    ),
                    [excess],
                )? as i64;
                report.deleted += n as u64;
                excess -= n;
            }
        }
        tx.commit()?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::temp_dir;
    use crate::StoreKey;

    fn note(title: &str, sev: Severity, at: i64, key: Option<&str>) -> NewNotification {
        NewNotification {
            source: Source::Smtp,
            origin: "192.168.137.92".into(),
            severity: sev,
            title: title.into(),
            body: format!("body of {title}"),
            tags: vec!["qnap".into()],
            raw: Some(b"raw".to_vec()),
            dedupe_key: key.map(Into::into),
            received_at: at,
        }
    }

    /// The inbox lists unread notifications first, newest first within each group; the
    /// limit keeps unread ones even when many newer ones were read.
    #[test]
    fn unread_first() {
        let (_t, s) = store("unread-first");
        let ids: Vec<i64> = (0..6)
            .map(|i| {
                s.insert_notification(note(&format!("n{i}"), Severity::Info, i, None), 0)
                    .unwrap()
                    .id()
            })
            .collect();
        s.set_read(&[ids[3], ids[4], ids[5]], true, 10).unwrap();
        let q = |unread_first| Query {
            unread_first,
            limit: 4,
            ..Default::default()
        };
        let got: Vec<i64> = s.list_notifications(&q(true)).unwrap().iter().map(|n| n.id).collect();
        assert_eq!(got, vec![ids[2], ids[1], ids[0], ids[5]]);
        let plain: Vec<i64> = s.list_notifications(&q(false)).unwrap().iter().map(|n| n.id).collect();
        assert_eq!(plain, vec![ids[5], ids[4], ids[3], ids[2]]);
    }

    /// The inbox query lists unread first; bulk actions must still reach every match once.
    #[test]
    fn matching_ids_ignore_unread_first() {
        let (_t, s) = store("bulk-unread");
        let ids: Vec<i64> = (0..1300)
            .map(|i| {
                s.insert_notification(note("x", Severity::Info, i, None), 0)
                    .unwrap()
                    .id()
            })
            .collect();
        // Unread: the oldest 1100; read: the newest 200.
        s.set_read(&ids[1100..], true, 10).unwrap();
        let q = Query {
            unread_first: true,
            ..Default::default()
        };
        let mut got = s.matching_ids(&q).unwrap();
        assert_eq!(got.len(), 1300, "every match, no duplicates");
        got.sort_unstable();
        got.dedup();
        assert_eq!(got.len(), 1300);
    }

    #[test]
    fn bulk_actions_follow_the_filter() {
        let (_t, s) = store("bulk");
        let mut ids = Vec::new();
        for i in 0..1205 {
            let sev = if i % 2 == 0 { Severity::Warning } else { Severity::Info };
            ids.push(s.insert_notification(note("x", sev, i, None), 0).unwrap().id());
        }
        let warn = Query {
            min_severity: Some(Severity::Warning),
            limit: 5,
            ..Default::default()
        };
        // Past one page of 1000, and the limit of the shown page is ignored.
        assert_eq!(s.matching_ids(&warn).unwrap().len(), 603);
        s.set_pinned(&[ids[0]], true).unwrap();
        assert_eq!(s.archive_matching(&warn, 9).unwrap(), 603);
        assert_eq!(s.counts().unwrap().archived, 603);
        let archived = Query {
            folder: Some(Folder::Archived),
            ..Default::default()
        };
        // Pinned ones stay.
        assert_eq!(s.delete_matching(&archived).unwrap(), 602);
        assert!(s.get_notification(ids[0]).unwrap().is_some());
        assert_eq!(s.counts().unwrap().inbox, 602);
    }

    fn store(name: &str) -> (crate::test_util::TempDb, Store) {
        let tmp = temp_dir(name);
        let s = Store::open(tmp.dir.join("n.db"), &StoreKey::generate().unwrap()).unwrap();
        (tmp, s)
    }

    #[test]
    fn insert_query_and_flags() {
        let (_t, s) = store("q");
        let a = s
            .insert_notification(note("Disk 3 SMART warning", Severity::Warning, 100, None), 0)
            .unwrap()
            .id();
        let b = s
            .insert_notification(note("Backup finished 100%", Severity::Info, 200, None), 0)
            .unwrap()
            .id();
        let all = s.list_notifications(&Query::default()).unwrap();
        assert_eq!(all.iter().map(|n| n.id).collect::<Vec<_>>(), vec![b, a]);
        assert_eq!(all[1].tags, vec!["qnap".to_string()]);

        let warn = s
            .list_notifications(&Query {
                min_severity: Some(Severity::Warning),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(warn.len(), 1);
        let txt = s
            .list_notifications(&Query {
                text: Some("smart".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(txt[0].id, a);
        // LIKE wildcards in the search text are literal.
        let pct = s
            .list_notifications(&Query {
                text: Some("100%".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(pct.len(), 1);
        assert_eq!(pct[0].id, b);

        s.set_read(&[a], true, 300).unwrap();
        assert_eq!(
            s.counts().unwrap(),
            Counts {
                inbox: 2,
                unread: 1,
                archived: 0
            }
        );
        s.set_pinned(&[b], true).unwrap();
        assert!(s.get_notification(b).unwrap().unwrap().pinned);
        assert_eq!(s.get_raw(a).unwrap().as_deref(), Some(&b"raw"[..]));

        let page = s
            .list_notifications(&Query {
                before_id: Some(b),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.len(), 1);
        s.delete(&[a]).unwrap();
        assert!(s.get_notification(a).unwrap().is_none());
    }

    #[test]
    fn dedupe_merges_within_window() {
        let (_t, s) = store("d");
        let first = s
            .insert_notification(note("UPS on battery", Severity::Error, 1000, Some("ups:ob")), 300)
            .unwrap();
        s.set_read(&[first.id()], true, 1001).unwrap();
        let again = s
            .insert_notification(note("UPS on battery", Severity::Error, 1100, Some("ups:ob")), 300)
            .unwrap();
        assert_eq!(again, InsertOutcome::Merged(first.id()));
        assert!(!s.get_notification(first.id()).unwrap().unwrap().read);
        let later = s
            .insert_notification(note("UPS on battery", Severity::Error, 2000, Some("ups:ob")), 300)
            .unwrap();
        assert!(matches!(later, InsertOutcome::Inserted(_)));
    }

    #[test]
    fn retention_archives_deletes_and_caps() {
        let (_t, s) = store("r");
        let mut ids = Vec::new();
        for i in 0..6 {
            ids.push(
                s.insert_notification(note(&format!("n{i}"), Severity::Info, i, None), 0)
                    .unwrap()
                    .id(),
            );
        }
        // n0, n1 read 10 days ago; n1 pinned; n2 read just now.
        s.set_read(&ids[0..2], true, 0).unwrap();
        s.set_pinned(&[ids[1]], true).unwrap();
        s.set_read(&[ids[2]], true, 10 * DAY).unwrap();
        let now = 10 * DAY;
        let policy = RetentionPolicy {
            archive_read_after_days: Some(7),
            delete_archived_after_days: Some(30),
            max_notifications: None,
        };
        let r = s.apply_retention(&policy, now).unwrap();
        assert_eq!(
            r,
            RetentionReport {
                archived: 1,
                deleted: 0
            }
        );
        assert_eq!(s.get_notification(ids[0]).unwrap().unwrap().folder, Folder::Archived);
        assert_eq!(s.get_notification(ids[1]).unwrap().unwrap().folder, Folder::Inbox);

        let r = s.apply_retention(&policy, now + 31 * DAY).unwrap();
        assert_eq!(r.deleted, 1);
        assert!(s.get_notification(ids[0]).unwrap().is_none());

        // Cap: 5 left (n1 pinned, n2 read, n3..n5 unread). Cap 3 removes read n2 only;
        // unread and pinned are kept even above the cap.
        let cap = RetentionPolicy {
            archive_read_after_days: None,
            delete_archived_after_days: None,
            max_notifications: Some(3),
        };
        let r = s.apply_retention(&cap, now).unwrap();
        assert_eq!(r.deleted, 1);
        assert!(s.get_notification(ids[2]).unwrap().is_none());
        assert!(s.get_notification(ids[1]).unwrap().is_some());
    }
}
