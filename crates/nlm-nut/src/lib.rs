//! NUT client and UPS monitoring logic.
//!
//! `client`, `models` and `parser` are ported from WinNUT-Client-RS
//! (MIT, see `LICENSE-MIT`). `shutdown`, `history` and `events` hold the decision logic that
//! WinNUT-Client-RS kept inside its Tauri command / React hooks, extracted here as pure,
//! testable state machines so the Windows service can drive them.

pub mod client;
pub mod events;
pub mod history;
pub mod models;
pub mod parser;
pub mod shutdown;
