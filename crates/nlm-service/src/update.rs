//! Update check and download (M6). `latest.json` of the newest release says which installer to
//! fetch; the installer is downloaded over HTTPS, its minisign signature (and, when this build
//! lists approvers, the maintainer's YubiKey approval) is checked against keys compiled into the
//! program, and it is kept in the data folder (only administrators and the service can write
//! there); the control center then starts it through UAC. Once a day the service checks and
//! notifies about a new version.

use crate::app::App;
use crate::httpc;
use crate::now;
use log::{info, warn};
use nlm_core::notification::{NewNotification, Severity, Source};
use nlm_core::update::{
    approval_required, info_from_manifest, installer_file_name, signing_configured, verify_installer, UpdateInfo,
    MANIFEST_URL, MAX_INSTALLER_BYTES, MAX_MANIFEST_BYTES,
};
use nlm_core::update_core::Manifest;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

const TIMEOUT: Duration = Duration::from_secs(60);

async fn manifest() -> Result<(UpdateInfo, Manifest), String> {
    if !signing_configured() {
        return Err("this build has no update signing key: automatic updates are disabled".into());
    }
    let r = httpc::download(MANIFEST_URL, &[], TIMEOUT, MAX_MANIFEST_BYTES)
        .await
        .map_err(|e| e.message)?;
    if r.status == 404 {
        return Err("no published release with latest.json yet".into());
    }
    httpc::check(&r, "GitHub").map_err(|e| e.message)?;
    info_from_manifest(&r.body, env!("CARGO_PKG_VERSION"))
}

/// Reads the latest release.
pub async fn check() -> Result<UpdateInfo, String> {
    manifest().await.map(|(i, _)| i)
}

/// Downloads and verifies the installer; returns its path in the data folder.
pub async fn download(app: &App) -> Result<PathBuf, String> {
    let (info, m) = manifest().await?;
    if !info.newer {
        return Err(format!("{} is the latest version", info.current));
    }
    info!("update: downloading {}", m.url);
    let r = httpc::download(&m.url, &[], Duration::from_secs(600), MAX_INSTALLER_BYTES)
        .await
        .map_err(|e| e.message)?;
    httpc::check(&r, "download").map_err(|e| e.message)?;
    verify_installer(&r.bytes, &m)?;
    let dir = app.data_dir().join("updates");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Nothing from earlier attempts stays around.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let path = dir.join(installer_file_name(&info.latest));
    std::fs::write(&path, &r.bytes).map_err(|e| e.to_string())?;
    info!(
        "update: {} verified (signature{}; sha256 {})",
        path.display(),
        if approval_required() {
            " + maintainer approval"
        } else {
            ""
        },
        nlm_core::update_core::hex(&nlm_core::update_core::sha256(&r.bytes))
    );
    Ok(path)
}

/// Daily check: notifies once per new version.
pub fn start(app: Arc<App>, mut stop: watch::Receiver<bool>) {
    tokio::spawn(async move {
        // Not right at start-up.
        let mut wait = Duration::from_secs(600);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = stop.changed() => break,
            }
            wait = Duration::from_secs(86_400);
            let cfg = app.config().await.updates;
            if !cfg.daily || !signing_configured() {
                continue;
            }
            match check().await {
                Ok(i) if i.newer => {
                    let n = NewNotification {
                        source: Source::System,
                        origin: "NasLanManager".into(),
                        severity: Severity::Notice,
                        title: format!("NasLanManager {} 已推出", i.latest),
                        body: format!(
                            "目前版本 {}。可在控制中心的「關於」頁下載並安裝。\n{}",
                            i.current, i.page
                        ),
                        tags: vec!["update".into()],
                        raw: None,
                        dedupe_key: Some(format!("update:{}", i.latest)),
                        received_at: now(),
                    };
                    // One notification per version: the dedupe key keeps repeats merged.
                    let _ = app.ingest(n.clamp()).await;
                }
                Ok(_) => {}
                Err(e) => warn!("update: {e}"),
            }
        }
    });
}
