//! Where the service keeps its files.

use std::path::PathBuf;

/// Service mode: `%ProgramData%\NasLanManager`. Console (dev) mode:
/// `%LOCALAPPDATA%\NasLanManager-dev`. `NLM_DATA_DIR` overrides both.
pub fn data_dir(dev: bool) -> PathBuf {
    if let Some(d) = std::env::var_os("NLM_DATA_DIR") {
        return PathBuf::from(d);
    }
    let product = nlm_core::PRODUCT;
    if dev {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(format!("{product}-dev"))
    } else {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join(product)
    }
}

pub fn db_path(dir: &std::path::Path) -> PathBuf {
    dir.join("nlm.db")
}

pub fn key_path(dir: &std::path::Path) -> PathBuf {
    dir.join("db.key")
}

pub fn config_path(dir: &std::path::Path) -> PathBuf {
    dir.join("config.json")
}

pub fn log_dir(dir: &std::path::Path) -> PathBuf {
    dir.join("logs")
}
