//! Packs the program files into the installer.
//!
//! Source folder: `NLM_PAYLOAD_DIR` (set by `scripts\build-installer.ps1`; missing files are
//! then a build error), else a guess from OUT_DIR (`<target>/<profile>`; wrong when cargo's
//! `build-dir` is separate from the target dir). Without the files the payload is empty and
//! the installer refuses to install, so a plain `cargo build` of the workspace still works.

#[allow(dead_code)] // unpack() is the installer's
#[path = "src/payload.rs"]
mod payload;

#[path = "../../build_res.rs"]
mod build_res;

use std::path::{Path, PathBuf};

const PROGRAMS: [&str; 3] = ["nlm-service.exe", "nlm-manager.exe", "nlm-cli.exe"];
const DOCS: [&str; 2] = ["LICENSE", "README.md"];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/payload.rs");
    println!("cargo:rerun-if-env-changed=NLM_PAYLOAD_DIR");
    // Changed by the build script on every packaging run to force a repack.
    println!("cargo:rerun-if-env-changed=NLM_PACK_STAMP");

    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let root = manifest.ancestors().nth(2).unwrap_or(&manifest).to_path_buf();
    // OUT_DIR = <target>/<profile>/build/<pkg>-<hash>/out
    let profile_dir = out.ancestors().nth(3).map(Path::to_path_buf);
    let dir = std::env::var_os("NLM_PAYLOAD_DIR").map(PathBuf::from).or(profile_dir);

    let mut entries = Vec::new();
    let mut missing = Vec::new();
    if let Some(dir) = &dir {
        for name in PROGRAMS {
            let p = dir.join(name);
            match std::fs::read(&p) {
                Ok(data) => {
                    println!("cargo:rerun-if-changed={}", p.display());
                    entries.push(payload::Entry {
                        name: name.into(),
                        data,
                    });
                }
                Err(_) => missing.push(name),
            }
        }
    }
    // Only a complete set is packed; a partial installer would leave a broken install.
    if !missing.is_empty() && std::env::var_os("NLM_PAYLOAD_DIR").is_some() {
        // Packaging was asked for explicitly: fail instead of producing an empty installer.
        panic!(
            "NLM_PAYLOAD_DIR={}: missing {}",
            dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default(),
            missing.join(", ")
        );
    }
    if !missing.is_empty() {
        println!(
            "cargo:warning=installer payload is empty (missing {}); use scripts\\build-installer.ps1",
            missing.join(", ")
        );
        entries.clear();
    } else {
        for name in DOCS {
            let p = root.join(name);
            println!("cargo:rerun-if-changed={}", p.display());
            if let Ok(data) = std::fs::read(&p) {
                entries.push(payload::Entry {
                    name: name.into(),
                    data,
                });
            }
        }
    }
    std::fs::write(out.join("payload.bin"), payload::pack(&entries)).expect("write payload");

    build_res::embed_app_icon();

    // UAC: the installer always runs elevated (service, %ProgramFiles%, HKLM).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator'");
    }
}
