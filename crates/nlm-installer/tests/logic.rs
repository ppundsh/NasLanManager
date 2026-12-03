//! The installer's platform-independent logic (argument parsing, payload format) tested
//! outside the installer binary: that binary carries a requireAdministrator manifest, so
//! its own test executable could not start without elevation (os error 740).

#![allow(dead_code)]

#[path = "../src/payload.rs"]
mod payload;
#[path = "../src/plan.rs"]
mod plan;
