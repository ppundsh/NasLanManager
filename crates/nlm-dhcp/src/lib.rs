//! DHCPv4 for one directly attached segment.
//!
//! `pool` decides who gets which address; `server` turns a decoded client message into the
//! reply (no sockets here, so everything is testable on any platform). The Windows socket
//! loop lives in the service (CLAUDE.md §5).

// Force the critical-section implementation into the link (see Cargo.toml).
use critical_section as _;

pub mod pool;
pub mod server;

pub use pool::{Lease, LeaseState, Nak, Pool, PoolError};
pub use server::{handle, ServerParams};
