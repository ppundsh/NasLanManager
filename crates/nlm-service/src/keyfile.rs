//! Loads or creates the database key.
//!
//! On Windows the key file holds a DPAPI blob protected in the scope of the account running
//! the service (LocalSystem), so only SYSTEM can unwrap it; the data folder is additionally
//! restricted to SYSTEM and Administrators. Elsewhere (tests, development) the raw key is
//! stored, which is fine because nothing real is kept there.

use nlm_store::StoreKey;
use std::io;
use std::path::Path;

/// Mixed into the DPAPI protection so other software using DPAPI as SYSTEM cannot unwrap
/// the blob by accident.
#[cfg(windows)]
const ENTROPY: &[u8] = b"NasLanManager db key v1";

pub fn load_or_create(path: &Path) -> io::Result<StoreKey> {
    match std::fs::read(path) {
        Ok(blob) => {
            let raw = unprotect(&blob)?;
            StoreKey::from_bytes(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let key = StoreKey::generate().map_err(|e| io::Error::other(e.to_string()))?;
            let blob = protect(key.as_bytes())?;
            let tmp = path.with_extension("key.tmp");
            std::fs::write(&tmp, blob)?;
            std::fs::rename(&tmp, path)?;
            Ok(key)
        }
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
fn protect(data: &[u8]) -> io::Result<Vec<u8>> {
    crate::winsec::dpapi_protect(data, ENTROPY)
}

#[cfg(windows)]
fn unprotect(blob: &[u8]) -> io::Result<Vec<u8>> {
    crate::winsec::dpapi_unprotect(blob, ENTROPY)
}

#[cfg(not(windows))]
fn protect(data: &[u8]) -> io::Result<Vec<u8>> {
    Ok(data.to_vec())
}

#[cfg(not(windows))]
fn unprotect(blob: &[u8]) -> io::Result<Vec<u8>> {
    Ok(blob.to_vec())
}

#[cfg(test)]
mod tests {
    #[test]
    fn creates_then_reloads_same_key() {
        let dir = std::env::temp_dir().join(format!("nlm-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("db.key");
        let _ = std::fs::remove_file(&p);
        let a = super::load_or_create(&p).unwrap();
        let b = super::load_or_create(&p).unwrap();
        assert_eq!(a.as_bytes(), b.as_bytes());
        // Windows keeps a file open until the aborted tasks finish: a leftover temp dir is fine.
        let _ = std::fs::remove_dir_all(&dir);
    }
}
