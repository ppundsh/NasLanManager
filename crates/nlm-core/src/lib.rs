//! Platform-neutral building blocks shared by the service, the manager and the CLI.

pub mod config;
pub mod forward;
pub mod guard;
pub mod nas;
pub mod net;
pub mod netplan;
pub mod notification;
pub mod ntp;
pub mod sbom;
pub mod smtp;
pub mod snmp;
pub mod token;
pub mod update;
pub mod update_core;
pub mod ups;
pub mod usm;

/// Product name; also the prefix of every Windows object this software creates
/// (service, NetNat, firewall rules, named pipe).
pub const PRODUCT: &str = "NasLanManager";
