//! Updates (M6), the CBXShell way: every release carries `latest.json` with the installer URL,
//! a minisign (Ed25519) signature made by CI, and optionally a maintainer YubiKey approval of
//! `version + sha256`. The public keys are compiled in (`assets/updater.pub`,
//! `assets/release-approvers.pub`); only release assets of [`REPO`] are accepted, and only
//! newer versions.

use crate::update_core::{self, Manifest};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// Check once a day and notify about a new version.
    pub daily: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self { daily: true }
    }
}

impl UpdateConfig {
    pub fn issue(&self) -> Option<&'static str> {
        None
    }
}

/// The repository releases come from. Fixed at build time: a configurable repository would let
/// anyone who can edit the configuration point the updater elsewhere.
pub const REPO: &str = "ppundsh/NasLanManager";
pub const RELEASES_PAGE: &str = "https://github.com/ppundsh/NasLanManager/releases";
/// `latest.json` of the newest published (non-draft) release.
pub const MANIFEST_URL: &str = "https://github.com/ppundsh/NasLanManager/releases/latest/download/latest.json";
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_INSTALLER_BYTES: usize = 256 * 1024 * 1024;

/// minisign public key that verifies installers (CI signs every release with its secret key).
pub const PUBLIC_KEY_FILE: &str = include_str!("../../../assets/updater.pub");
/// Maintainer YubiKey keys; once one is listed, every update also needs their approval.
pub const APPROVERS_FILE: &str = include_str!("../../../assets/release-approvers.pub");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub newer: bool,
    pub page: String,
    /// Installer URL (always a release asset of [`REPO`]).
    pub url: String,
    pub notes: String,
    pub pub_date: String,
    /// The release carries a maintainer approval (checked again after the download).
    pub approved: bool,
    /// This build requires that approval.
    pub approval_required: bool,
}

/// "x64" (the installer's file name suffix).
pub fn arch() -> &'static str {
    "x64"
}

/// True when this build has an update signing key (without one, updates are disabled).
pub fn signing_configured() -> bool {
    update_core::normalize_public_key(PUBLIC_KEY_FILE).is_some()
}

/// True when this build requires a YubiKey approval for updates.
pub fn approval_required() -> bool {
    approval_required_with(APPROVERS_FILE)
}

fn approval_required_with(approvers: &str) -> bool {
    !update_core::parse_approver_keys(approvers).is_empty()
        || !update_core::parse_openpgp_approver_keys(approvers).is_empty()
}

/// Compares versions; a pre-release counts as older than the release.
pub fn newer(latest: &str, current: &str) -> bool {
    update_core::is_newer(latest, current)
}

/// Parses `latest.json` into what the control center shows.
pub fn info_from_manifest(text: &str, current: &str) -> Result<(UpdateInfo, Manifest), String> {
    let m = update_core::parse_manifest(text)?;
    let latest = m.version.trim_start_matches(['v', 'V']).to_string();
    let info = UpdateInfo {
        current: current.to_string(),
        newer: newer(&latest, current),
        page: format!(
            "{RELEASES_PAGE}/tag/v{}",
            update_core::sanitize_version_for_file(&latest)
        ),
        latest,
        url: m.url.clone(),
        notes: m.notes.clone(),
        pub_date: m.pub_date.clone(),
        approved: !m.approval.trim().is_empty(),
        approval_required: approval_required(),
    };
    Ok((info, m))
}

/// Checks a downloaded installer: a Windows executable, signed with the release key, and (when
/// this build lists approvers) approved by a maintainer YubiKey over `version + sha256`.
pub fn verify_installer(data: &[u8], m: &Manifest) -> Result<(), String> {
    verify_installer_with(data, m, PUBLIC_KEY_FILE, APPROVERS_FILE)
}

pub fn verify_installer_with(data: &[u8], m: &Manifest, public_key: &str, approvers: &str) -> Result<(), String> {
    if data.len() < 2 || &data[..2] != b"MZ" {
        return Err("the download is not a Windows executable".into());
    }
    let key = update_core::normalize_public_key(public_key).ok_or("this build has no update signing key")?;
    let pk = minisign_verify::PublicKey::from_base64(&key).map_err(|e| format!("public key: {e}"))?;
    let sig = minisign_verify::Signature::decode(&m.signature).map_err(|e| format!("signature: {e}"))?;
    pk.verify(data, &sig, true)
        .map_err(|e| format!("installer signature verification failed: {e}"))?;
    verify_approval(data, m, approvers)
}

fn verify_approval(data: &[u8], m: &Manifest, approvers: &str) -> Result<(), String> {
    use update_core::*;
    let sk_keys = parse_approver_keys(approvers);
    let pgp_keys = parse_openpgp_approver_keys(approvers);
    if sk_keys.is_empty() && pgp_keys.is_empty() {
        return Ok(()); // approval not configured for this build
    }
    let fail = |e: &str| format!("maintainer YubiKey approval missing or invalid: {e}");
    if m.approval.trim().is_empty() {
        return Err(fail("no approval in latest.json"));
    }
    let version = m.version.trim_start_matches(['v', 'V']);
    let statement = approval_statement(version, &hex(&sha256(data)));
    let checks: Vec<Ed25519Check> = if is_openpgp_approval(&m.approval) {
        prepare_openpgp_approval_checks(&m.approval, statement.as_bytes(), &pgp_keys).map_err(|e| fail(&e))?
    } else {
        vec![prepare_approval_check(&m.approval, statement.as_bytes(), &sk_keys).map_err(|e| fail(&e))?]
    };
    let ok = checks.iter().any(|c| {
        match (
            ed25519_compact::PublicKey::from_slice(&c.public_key),
            ed25519_compact::Signature::from_slice(&c.signature),
        ) {
            (Ok(pk), Ok(sig)) => pk.verify(&c.message, &sig).is_ok(),
            _ => false,
        }
    });
    if ok {
        Ok(())
    } else {
        Err(fail("signature does not match an approver key"))
    }
}

/// File name the verified installer is saved under.
pub fn installer_file_name(version: &str) -> String {
    format!(
        "NasLanManager-Setup-{}-{}.exe",
        update_core::sanitize_version_for_file(version.trim_start_matches(['v', 'V'])),
        arch()
    )
}

/// Whether `path` names a downloaded installer directly inside `updates_dir`
/// (`%ProgramData%\NasLanManager\updates`), judged from the text alone: that folder is
/// readable only by administrators and the service, so the control center (an ordinary
/// user) cannot look at the file; the elevated installer can. No `.`/`..`, no stream
/// (`:`), no `\\?\` forms, and the installer's own name in plain characters (no quote or
/// space: the path is put on nlm-cli's command line).
pub fn is_update_installer(path: &str, updates_dir: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    let (p, d) = (norm(path), norm(updates_dir));
    if d.is_empty() || p.split('\\').any(|c| c.is_empty() || c == "." || c == "..") {
        return false;
    }
    let Some((parent, name)) = p.rsplit_once('\\') else {
        return false;
    };
    // Only the characters our installer names use: the path goes on a command line.
    let plain = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    parent == d && plain && name.starts_with("naslanmanager-setup-") && name.ends_with(".exe")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_compact::{KeyPair, Seed};

    #[test]
    fn update_installer_paths() {
        let d = r"C:\ProgramData\NasLanManager\updates";
        assert!(is_update_installer(
            r"C:\ProgramData\NasLanManager\updates\NasLanManager-Setup-0.1.3-x64.exe",
            d
        ));
        assert!(is_update_installer(
            r"c:/programdata/naslanmanager/updates/NasLanManager-Setup-0.1.3-x64.exe",
            d
        ));
        for bad in [
            r"C:\ProgramData\NasLanManager\updates\other.exe",
            r"C:\ProgramData\NasLanManager\updates\NasLanManager-Setup-0.1.3-x64.msi",
            r"C:\ProgramData\NasLanManager\updates\sub\NasLanManager-Setup-0.1.3-x64.exe",
            r"C:\ProgramData\NasLanManager\updates\..\NasLanManager-Setup-0.1.3-x64.exe",
            r"C:\Users\x\Downloads\NasLanManager-Setup-0.1.3-x64.exe",
            r"C:\ProgramData\NasLanManager\updates\NasLanManager-Setup-0.1.3-x64.exe:evil.exe",
            r"\\?\C:\ProgramData\NasLanManager\updates\NasLanManager-Setup-0.1.3-x64.exe",
            r"NasLanManager-Setup-0.1.3-x64.exe",
            // It goes on a command line (nlm-cli update install "<path>"): no quote, no
            // control characters, no argument of its own.
            "C:\\ProgramData\\NasLanManager\\updates\\NasLanManager-Setup-1\" --dir C:\\x .exe",
            "C:\\ProgramData\\NasLanManager\\updates\\NasLanManager-Setup-1\n.exe",
            "C:\\ProgramData\\NasLanManager\\updates\\NasLanManager-Setup-1 --x.exe",
        ] {
            assert!(!is_update_installer(bad, d), "{bad}");
        }
        assert!(!is_update_installer(r"C:\x\NasLanManager-Setup-1.exe", ""));
    }

    fn b64(b: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            out.push(A[(n >> 18) as usize & 63] as char);
            out.push(A[(n >> 12) as usize & 63] as char);
            out.push(if c.len() > 1 {
                A[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
        }
        out
    }

    /// A legacy ("Ed") minisign key and signature made with ed25519-compact.
    fn minisign(seed: u8, data: &[u8]) -> (String, String) {
        let kp = KeyPair::from_seed(Seed::new([seed; 32]));
        let id = [7u8; 8];
        let mut pk = b"Ed".to_vec();
        pk.extend_from_slice(&id);
        pk.extend_from_slice(kp.pk.as_ref());
        let sig = kp.sk.sign(data, None);
        let mut line = b"Ed".to_vec();
        line.extend_from_slice(&id);
        line.extend_from_slice(sig.as_ref());
        let trusted = "timestamp:1700000000\tfile:NasLanManager-Setup.exe";
        let mut g = sig.as_ref().to_vec();
        g.extend_from_slice(trusted.as_bytes());
        let global = kp.sk.sign(&g, None);
        let text = format!(
            "untrusted comment: test\n{}\ntrusted comment: {trusted}\n{}",
            b64(&line),
            b64(global.as_ref())
        );
        (format!("untrusted comment: minisign public key\n{}", b64(&pk)), text)
    }

    fn manifest(sig: &str, version: &str) -> String {
        format!(
            r#"{{"version":"{version}","notes":"n","pub_date":"2026-11-22T00:00:00Z",
            "platforms":{{"windows-x86_64":{{"url":"https://github.com/ppundsh/NasLanManager/releases/download/v{version}/NasLanManager-Setup-{version}-x64.exe","signature":"{}"}}}}}}"#,
            b64(sig.as_bytes())
        )
    }

    #[test]
    fn versions() {
        assert!(newer("v0.2.0", "0.1.9"));
        assert!(newer("1.2.10", "1.2.9"));
        assert!(!newer("1.2", "1.2.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(newer("0.2.0", "0.2.0-rc1"));
        assert!(!newer("0.2.0-rc2", "0.2.0"));
        assert!(UpdateConfig::default().issue().is_none());
        assert_eq!(installer_file_name("v1.2.3"), "NasLanManager-Setup-1.2.3-x64.exe");
    }

    #[test]
    fn signed_installer_verifies() {
        let data = b"MZ installer bytes".to_vec();
        let (pk, sig) = minisign(1, &data);
        let (info, m) = info_from_manifest(&manifest(&sig, "0.9.0"), "0.1.0").unwrap();
        assert!(info.newer && info.latest == "0.9.0" && !info.approved);
        assert!(info.page.ends_with("/tag/v0.9.0"));
        verify_installer_with(&data, &m, &pk, "").unwrap();
        // Tampered data, another key, a non-executable, no key at all.
        let mut bad = data.clone();
        bad[5] ^= 1;
        assert!(verify_installer_with(&bad, &m, &pk, "").is_err());
        let (other, _) = minisign(2, &data);
        assert!(verify_installer_with(&data, &m, &other, "").is_err());
        assert!(verify_installer_with(b"PK zip", &m, &pk, "").is_err());
        assert!(verify_installer_with(&data, &m, "# none\n", "").is_err());
        // Approvers listed but no approval in the manifest.
        assert!(verify_installer_with(&data, &m, &pk, APPROVERS_FILE).is_err() || !approval_required());
    }

    #[test]
    fn foreign_urls_are_refused() {
        let (_, sig) = minisign(1, b"MZ");
        let ok = manifest(&sig, "0.9.0");
        let evil = ok.replace("ppundsh/NasLanManager", "someone/else");
        assert!(info_from_manifest(&evil, "0.1.0").is_err());
        let dots = ok.replace("download/v0.9.0", "download/../../x");
        assert!(info_from_manifest(&dots, "0.1.0").is_err());
        let plain = ok.replace("https://github.com", "http://github.com");
        assert!(info_from_manifest(&plain, "0.1.0").is_err());
    }
}
