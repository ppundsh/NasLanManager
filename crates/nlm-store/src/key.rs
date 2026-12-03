//! The 256-bit database key. On Windows the service protects it with DPAPI before writing it
//! to disk (CLAUDE.md §7); this type only holds and formats it.

use crate::StoreError;

#[derive(Clone)]
pub struct StoreKey([u8; 32]);

impl StoreKey {
    pub fn generate() -> Result<Self, StoreError> {
        let mut k = [0u8; 32];
        getrandom::fill(&mut k).map_err(|e| StoreError::Key(e.to_string()))?;
        Ok(Self(k))
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, StoreError> {
        let arr: [u8; 32] = b
            .try_into()
            .map_err(|_| StoreError::Key("key must be 32 bytes".into()))?;
        Ok(Self(arr))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(crate) fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl std::fmt::Debug for StoreKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoreKey(…)")
    }
}

impl Drop for StoreKey {
    fn drop(&mut self) {
        // Best effort; not a guarantee against copies made by the allocator or the engine.
        for b in self.0.iter_mut() {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}
