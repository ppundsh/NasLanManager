//! Payload format embedded in the installer: the program files, each deflate-compressed.
//! Shared with `build.rs` (which packs) through `#[path]`.
//!
//! ```text
//! "NLMPAY01" | u32 count | count × ( u16 name_len | name | u64 raw_len | u64 packed_len | packed )
//! ```
//! All integers little-endian.

pub const MAGIC: &[u8; 8] = b"NLMPAY01";
/// Limits checked when unpacking (the payload is built by us, but a damaged file must not
/// make the installer allocate without bound).
pub const MAX_FILES: usize = 64;
pub const MAX_FILE_BYTES: usize = 256 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub data: Vec<u8>,
}

/// Plain file names only: no separators, drive letters, `..`, or device-like names.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Used by `build.rs` and the tests; the installer itself only unpacks.
#[allow(dead_code)]
pub fn pack(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        assert!(valid_name(&e.name), "bad payload name {}", e.name);
        let packed = miniz_oxide::deflate::compress_to_vec(&e.data, 9);
        out.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        out.extend_from_slice(e.name.as_bytes());
        out.extend_from_slice(&(e.data.len() as u64).to_le_bytes());
        out.extend_from_slice(&(packed.len() as u64).to_le_bytes());
        out.extend_from_slice(&packed);
    }
    out
}

struct Reader<'a> {
    b: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.b.len() < n {
            return Err("payload is truncated".into());
        }
        let (a, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(a)
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap_or_default()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap_or_default()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap_or_default()))
    }
}

pub fn unpack(bytes: &[u8]) -> Result<Vec<Entry>, String> {
    let mut r = Reader { b: bytes };
    if r.take(8)? != MAGIC {
        return Err("not an installer payload".into());
    }
    let count = r.u32()? as usize;
    if count > MAX_FILES {
        return Err("payload lists too many files".into());
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let n = r.u16()? as usize;
        let name = String::from_utf8(r.take(n)?.to_vec()).map_err(|_| "bad file name in payload")?;
        if !valid_name(&name) {
            return Err(format!("bad file name in payload: {name}"));
        }
        let raw = r.u64()? as usize;
        let packed = r.u64()? as usize;
        if raw > MAX_FILE_BYTES || packed > MAX_FILE_BYTES {
            return Err(format!("{name}: too large"));
        }
        let data = miniz_oxide::inflate::decompress_to_vec_with_limit(r.take(packed)?, raw)
            .map_err(|e| format!("{name}: damaged ({:?})", e.status))?;
        if data.len() != raw {
            return Err(format!("{name}: size mismatch"));
        }
        out.push(Entry { name, data });
    }
    if !r.b.is_empty() {
        return Err("trailing bytes after payload".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let files = vec![
            Entry {
                name: "nlm-service.exe".into(),
                data: (0..100_000u32).map(|i| (i % 251) as u8).collect(),
            },
            Entry {
                name: "LICENSE".into(),
                data: b"GPL".to_vec(),
            },
            Entry {
                name: "empty.txt".into(),
                data: vec![],
            },
        ];
        let packed = pack(&files);
        assert!(packed.len() < 30_000, "compressed: {}", packed.len());
        assert_eq!(unpack(&packed).unwrap(), files);
    }

    #[test]
    fn rejects_damage() {
        let packed = pack(&[Entry {
            name: "a.exe".into(),
            data: vec![7; 5000],
        }]);
        assert!(unpack(&packed[..packed.len() - 3]).is_err());
        let mut bad = packed.clone();
        bad[0] = b'X';
        assert!(unpack(&bad).is_err());
        let mut extra = packed.clone();
        extra.push(0);
        assert!(unpack(&extra).is_err());
        assert_eq!(unpack(&pack(&[])).unwrap(), vec![]);
    }

    #[test]
    fn names() {
        for ok in ["nlm-manager.exe", "README.md", "LICENSE", "a_b-c.1"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "..", "a/b", "a\\b", "C:x", ".hidden", "a..b", "x y", "名.exe"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
