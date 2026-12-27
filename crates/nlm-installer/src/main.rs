//! nlm-installer: installs, updates and uninstalls NasLanManager (administrator rights,
//! `%ProgramFiles%\NasLanManager`, Windows service). See `win.rs` for the steps.
//!
//!   nlm-installer [--quiet] [--dir <folder>] [--lang zh-TW|en]
//!   nlm-installer --update [--dir <folder>] [--wait-pid <pid>]
//!   nlm-installer --uninstall [--quiet] [--purge-data]   (also: uninstall.exe)
//!
//! The graphical wizard (nlm-fluent) comes later; this skeleton confirms with message boxes.

// Always a GUI program (no console window); from a terminal, messages of `--quiet` runs go
// to that terminal.
#![windows_subsystem = "windows"]

#[cfg_attr(not(windows), allow(dead_code))]
mod payload;
#[cfg_attr(not(windows), allow(dead_code))]
mod plan;

#[cfg(windows)]
mod folder;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    std::process::exit(win::main());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("nlm-installer runs on Windows only");
    std::process::exit(2);
}
