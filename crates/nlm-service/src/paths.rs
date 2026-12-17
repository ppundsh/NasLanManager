//! Where the service keeps its files.

use std::path::PathBuf;

/// Service mode: `%ProgramData%\NasLanManager`, from the known-folder API (not the
/// environment: `--revert-network` runs elevated with a user's environment). Console (dev)
/// mode: `%LOCALAPPDATA%\NasLanManager-dev`, which `NLM_DATA_DIR` overrides.
pub fn data_dir(dev: bool) -> PathBuf {
    let product = nlm_core::PRODUCT;
    if dev {
        if let Some(d) = std::env::var_os("NLM_DATA_DIR") {
            return PathBuf::from(d);
        }
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(format!("{product}-dev"))
    } else {
        let base = nlm_netcfg::program_data().unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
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

#[cfg(test)]
mod tests {
    /// The installed service (and `--revert-network`, run elevated from a user's
    /// environment by the uninstaller) never takes its data folder from the environment: a
    /// user could point it at a folder with a forged network journal.
    #[test]
    fn environment_overrides_only_the_dev_folder() {
        let fake = std::env::temp_dir().join("nlm-fake-data");
        // No other test reads or writes this variable.
        std::env::set_var("NLM_DATA_DIR", &fake);
        let (dev, service) = (super::data_dir(true), super::data_dir(false));
        std::env::remove_var("NLM_DATA_DIR");
        assert_eq!(dev, fake);
        assert_ne!(service, fake);
        assert!(service.ends_with(nlm_core::PRODUCT));
    }
}
