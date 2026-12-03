//! Encrypted embedded database.
//!
//! Everything persistent goes through this crate; other crates never write SQL. The engine is
//! SQLite3 Multiple Ciphers (SQLite with built-in page encryption, ChaCha20-Poly1305) through
//! rusqlite; see CLAUDE.md §7 and `vendor/README.zh-TW.md`.
//!
//! The API is synchronous. A `Store` owns one connection; callers serialize access (the service
//! keeps it in a mutex). Queries are small and local, so they run inline.

mod deliveries;
mod key;
mod notifications;
mod ups;

pub use deliveries::Delivery;

pub use key::StoreKey;
pub use nlm_core::notification::{Counts, InsertOutcome, Query, RetentionReport};

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("the database could not be decrypted (wrong key or corrupted file)")]
    Decrypt,
    #[error("corrupt row: {0}")]
    Corrupt(&'static str),
    #[error("key: {0}")]
    Key(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Bumped when the schema changes; migrations run in order up to this version.
const SCHEMA_VERSION: i64 = 2;

/// SQLite3MC cipher scheme. ChaCha20-Poly1305 is the library default; pinned here so a future
/// default change cannot make existing files unreadable.
const CIPHER: &str = "chacha20";

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens (or creates) the encrypted database at `path`.
    pub fn open(path: impl AsRef<Path>, key: &StoreKey) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI;
        let conn = Connection::open_with_flags(path, flags)?;
        // The cipher and key must be set before the first page is read.
        conn.pragma_update(None, "cipher", CIPHER)?;
        conn.pragma_update(None, "key", format!("x'{}'", key.to_hex()))?;
        // First real read: fails with SQLITE_NOTADB when the key is wrong.
        match conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)) {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::NotADatabase => {
                return Err(StoreError::Decrypt)
            }
            Err(e) => return Err(e.into()),
        }
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // Freed pages are overwritten (they are encrypted anyway, but this keeps deleted
        // notifications from lingering in reused pages of the WAL).
        conn.pragma_update(None, "secure_delete", true)?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let current: i64 = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if current < 1 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(notifications::SCHEMA_V1)?;
            tx.execute_batch(SCHEMA_V1_OTHER)?;
            tx.commit()?;
        }
        if current < 2 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(deliveries::SCHEMA_V2)?;
            tx.commit()?;
        }
        if current != SCHEMA_VERSION {
            self.conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(())
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Engine and cipher description, for diagnostics.
    pub fn engine(&self) -> String {
        let cipher: String = self
            .conn
            .query_row("PRAGMA cipher", [], |r| r.get(0))
            .unwrap_or_else(|_| "?".into());
        format!("SQLite {} / SQLite3MC, cipher {cipher}", rusqlite::version())
    }

    // ---- secrets (passwords and tokens for NAS / forwarding channels) ----

    pub fn put_secret(&self, name: &str, value: &[u8]) -> Result<()> {
        self.conn.execute(
            "INSERT INTO secrets (name, value) VALUES (?1, ?2) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            (name, value),
        )?;
        Ok(())
    }

    pub fn get_secret(&self, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM secrets WHERE name = ?1", [name], |r| r.get(0))
            .optional()?)
    }

    pub fn delete_secret(&self, name: &str) -> Result<()> {
        self.conn.execute("DELETE FROM secrets WHERE name = ?1", [name])?;
        Ok(())
    }
}

/// Tables other than notifications. UPS history and DHCP leases get their APIs in M1/M6.
const SCHEMA_V1_OTHER: &str = "
CREATE TABLE IF NOT EXISTS secrets (
    name  TEXT PRIMARY KEY,
    value BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS ups_history (
    id             INTEGER PRIMARY KEY,
    ts             INTEGER NOT NULL,
    ups            TEXT NOT NULL,
    status         TEXT NOT NULL,
    input_voltage  REAL,
    output_voltage REAL,
    load_percent   REAL,
    battery_charge REAL
);
CREATE INDEX IF NOT EXISTS ups_history_ts ON ups_history (ts);
CREATE TABLE IF NOT EXISTS dhcp_leases (
    mac        TEXT PRIMARY KEY,
    ip         TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    hostname   TEXT
);
";

#[cfg(test)]
pub(crate) mod test_util {
    pub struct TempDb {
        pub dir: std::path::PathBuf,
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub fn temp_dir(name: &str) -> TempDb {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).unwrap();
        let dir = std::env::temp_dir().join(format!("nlm-store-{name}-{}", u64::from_le_bytes(b)));
        std::fs::create_dir_all(&dir).unwrap();
        TempDb { dir }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::temp_dir;
    use super::*;

    #[test]
    fn encrypted_at_rest_and_wrong_key_fails() {
        let tmp = temp_dir("enc");
        let path = tmp.dir.join("t.db");
        let key = StoreKey::generate().unwrap();
        {
            let s = Store::open(&path, &key).unwrap();
            assert!(s.engine().contains("chacha20"), "{}", s.engine());
            s.put_secret("qnap.password", b"PLAINTEXT-MARKER").unwrap();
            // Force the WAL into the main file so the check below sees the data.
            s.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        for f in std::fs::read_dir(&tmp.dir).unwrap() {
            let bytes = std::fs::read(f.unwrap().path()).unwrap();
            assert!(!bytes.windows(16).any(|w| w == b"PLAINTEXT-MARKER"));
        }

        let s = Store::open(&path, &key).unwrap();
        assert_eq!(
            s.get_secret("qnap.password").unwrap().as_deref(),
            Some(&b"PLAINTEXT-MARKER"[..])
        );
        drop(s);

        let wrong = StoreKey::generate().unwrap();
        assert!(matches!(Store::open(&path, &wrong), Err(StoreError::Decrypt)));
    }

    #[test]
    fn store_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Store>();
    }
}
