//! NAS status (M6): what the service reads from the NAS (QNAP first) and shows on the NAS
//! page; changes become notifications. The adapter lives in the service (`nas.rs`).

use serde::{Deserialize, Serialize};

/// The NAS web interface. The account (user name and password) is only in the encrypted store
/// (`nas.username`, `nas.password`), never in the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NasConfig {
    pub enabled: bool,
    /// "http://192.168.137.92:8080" (QTS 4.3's default) or https://…
    pub url: String,
    /// Read from configurations written before the account moved to the encrypted store; the
    /// service moves it there at start-up. Never written back.
    #[serde(default, rename = "username", skip_serializing)]
    pub legacy_username: String,
    /// Check the NAS certificate (QNAP's default one is self-signed).
    pub verify_tls: bool,
    pub poll_minutes: u32,
    /// Warn above this disk temperature (°C).
    pub disk_temp_warn: u32,
    /// Warn when a volume is fuller than this (%).
    pub volume_warn_percent: u32,
}

impl Default for NasConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            legacy_username: String::new(),
            verify_tls: false,
            poll_minutes: 5,
            disk_temp_warn: 55,
            volume_warn_percent: 90,
        }
    }
}

impl NasConfig {
    pub fn issue(&self) -> Option<&'static str> {
        if !self.enabled {
            return None;
        }
        if !crate::forward::valid_url(&self.url, false) {
            Some("NAS: the address must be an http:// or https:// URL")
        } else if !(1..=1440).contains(&self.poll_minutes) {
            Some("NAS: poll interval must be 1–1440 minutes")
        } else if self.volume_warn_percent > 100 {
            Some("NAS: volume threshold must be 0–100 %")
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
pub enum NasLink {
    #[default]
    Off,
    Connecting,
    Connected,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NasSystem {
    pub model: String,
    pub hostname: String,
    pub firmware: String,
    pub serial: String,
    pub uptime_secs: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub mem_total_mb: Option<f64>,
    pub mem_free_mb: Option<f64>,
    pub cpu_temp_c: Option<f64>,
    pub sys_temp_c: Option<f64>,
    /// (name, rpm)
    pub fans: Vec<(String, u32)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NasDisk {
    pub slot: String,
    pub model: String,
    pub serial: String,
    pub capacity: String,
    /// As the NAS words it ("Good", "Warning", "Abnormal"…).
    pub health: String,
    pub temp_c: Option<f64>,
    /// Everything else the NAS reports about the disk (S.M.A.R.T. summary fields, type,
    /// firmware…), as (name, value) in the NAS's order.
    #[serde(default)]
    pub details: Vec<(String, String)>,
    /// S.M.A.R.T. attributes, when the NAS answers the attribute request.
    #[serde(default)]
    pub smart: Vec<SmartAttr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SmartAttr {
    pub id: String,
    pub name: String,
    pub value: String,
    pub worst: String,
    pub threshold: String,
    pub raw: String,
    /// As the NAS words it ("Good", "Warning"…).
    pub status: String,
}

/// A titled list of facts the NAS reported (firmware update, schedules…).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NasSection {
    pub title: String,
    pub items: Vec<(String, String)>,
}

impl NasDisk {
    pub fn healthy(&self) -> bool {
        let h = self.health.to_ascii_lowercase();
        h.is_empty() || h == "good" || h == "ok" || h == "normal" || h == "ready"
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NasVolume {
    pub name: String,
    pub status: String,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

impl NasVolume {
    pub fn used_percent(&self) -> Option<f64> {
        match (self.total_bytes, self.free_bytes) {
            (Some(t), Some(f)) if t > 0 => Some((t.saturating_sub(f)) as f64 * 100.0 / t as f64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NasStatus {
    pub link: NasLink,
    pub updated_at: Option<i64>,
    pub system: Option<NasSystem>,
    pub disks: Vec<NasDisk>,
    pub volumes: Vec<NasVolume>,
    pub password_set: bool,
    #[serde(default)]
    pub username_set: bool,
    /// Further facts (firmware update, schedules…), one section per NAS request that answered.
    #[serde(default)]
    pub sections: Vec<NasSection>,
}

/// A NAS user name as typed: not empty, no control characters.
pub fn username_issue(u: &str) -> Option<&'static str> {
    if u.trim().is_empty() || u.chars().any(char::is_control) || u.len() > 64 {
        Some("NAS: enter a user name")
    } else {
        None
    }
}

pub fn human_bytes(b: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

impl NasStatus {
    pub fn render(&self, now: i64) -> String {
        let mut o = String::new();
        let link = match &self.link {
            NasLink::Off => "off".to_string(),
            NasLink::Connecting => "connecting".to_string(),
            NasLink::Connected => "connected".to_string(),
            NasLink::Failed(e) => format!("failed: {e}"),
        };
        o.push_str(&format!("state     {link}\n"));
        if let Some(t) = self.updated_at {
            o.push_str(&format!("updated   {}s ago\n", (now - t).max(0)));
        }
        if let Some(s) = &self.system {
            o.push_str(&format!(
                "model     {} ({}) firmware {}\n",
                s.model, s.hostname, s.firmware
            ));
            let f = |x: Option<f64>, u: &str| x.map(|v| format!("{v:.0}{u}")).unwrap_or_else(|| "-".into());
            o.push_str(&format!(
                "cpu       {}  temp {}  system {}  memory {} free of {}\n",
                f(s.cpu_percent, " %"),
                f(s.cpu_temp_c, " °C"),
                f(s.sys_temp_c, " °C"),
                f(s.mem_free_mb, " MB"),
                f(s.mem_total_mb, " MB")
            ));
            if let Some(u) = s.uptime_secs {
                o.push_str(&format!("uptime    {} d {} h\n", u / 86_400, u % 86_400 / 3600));
            }
        }
        for d in &self.disks {
            o.push_str(&format!(
                "disk {:<4} {:<8} {} {} {}\n",
                d.slot,
                d.health,
                d.temp_c.map(|t| format!("{t:.0} °C")).unwrap_or_else(|| "-".into()),
                d.model,
                d.capacity
            ));
        }
        for v in &self.volumes {
            o.push_str(&format!(
                "volume    {} {} {} free of {}\n",
                v.name,
                v.status,
                v.free_bytes.map(human_bytes).unwrap_or_else(|| "-".into()),
                v.total_bytes.map(human_bytes).unwrap_or_else(|| "-".into())
            ));
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
        let v = NasVolume {
            total_bytes: Some(1000),
            free_bytes: Some(100),
            ..Default::default()
        };
        assert_eq!(v.used_percent(), Some(90.0));
        assert!(NasDisk {
            health: "Good".into(),
            ..Default::default()
        }
        .healthy());
        assert!(!NasDisk {
            health: "Abnormal".into(),
            ..Default::default()
        }
        .healthy());
        let mut c = NasConfig {
            enabled: true,
            ..Default::default()
        };
        assert!(c.issue().is_some());
        c.url = "http://192.168.137.92:8080".into();
        assert!(c.issue().is_none());
    }
}
