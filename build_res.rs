//! Shared by the build scripts (`#[path = "../../build_res.rs"]`): embeds `assets/app.ico` as
//! icon group 1 by writing a Windows `.res` file in Rust and handing it to the MSVC linker,
//! so no resource compiler (rc.exe, Windows SDK) is needed.
//!
//! `.res` layout: a sequence of entries, each a 32-byte header (sizes, type and name as
//! ordinals, flags, language) followed by the data, DWORD-aligned; the first entry is empty.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// MOVEABLE | PURE | DISCARDABLE, as rc.exe writes for icons.
const ICON_FLAGS: u16 = 0x1030;

fn entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    let mut h = Vec::with_capacity(32);
    h.extend_from_slice(&(data.len() as u32).to_le_bytes());
    h.extend_from_slice(&32u32.to_le_bytes());
    h.extend_from_slice(&[0xff, 0xff]);
    h.extend_from_slice(&kind.to_le_bytes());
    h.extend_from_slice(&[0xff, 0xff]);
    h.extend_from_slice(&name.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes()); // data version
    h.extend_from_slice(&flags.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // language neutral
    h.extend_from_slice(&0u32.to_le_bytes()); // version
    h.extend_from_slice(&0u32.to_le_bytes()); // characteristics
    out.extend_from_slice(&h);
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// `.res` bytes for an `.ico` file: one RT_ICON per image (ids 1..), RT_GROUP_ICON 1.
pub fn icon_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    if ico.len() < 6 || u16_at(ico, 0) != 0 || u16_at(ico, 2) != 1 {
        return Err("not an .ico file".into());
    }
    let count = u16_at(ico, 4) as usize;
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(count as u16).to_le_bytes());
    for i in 0..count {
        let e = 6 + i * 16;
        if ico.len() < e + 16 {
            return Err("truncated .ico directory".into());
        }
        let size = u32_at(ico, e + 8) as usize;
        let offset = u32_at(ico, e + 12) as usize;
        let data = ico.get(offset..offset + size).ok_or("truncated .ico image")?;
        let id = (i + 1) as u16;
        entry(&mut res, RT_ICON, id, 0x1010, data);
        // GRPICONDIRENTRY: the first 12 bytes of ICONDIRENTRY, then the resource id.
        group.extend_from_slice(&ico[e..e + 12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, ICON_FLAGS, &group);
    Ok(res)
}

/// Writes `app.res` into OUT_DIR and links it into the crate's binaries (MSVC only).
pub fn embed_app_icon() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let root = manifest.ancestors().nth(2).unwrap_or(&manifest).to_path_buf();
    let ico = root.join("assets").join("app.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let bytes = std::fs::read(&ico).unwrap_or_else(|e| panic!("{}: {e}", ico.display()));
    let res = icon_res(&bytes).unwrap_or_else(|e| panic!("{}: {e}", ico.display()));
    let out = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("app.res");
    std::fs::write(&out, res).expect("write app.res");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
