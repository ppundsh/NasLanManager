//! Low-battery shutdown policy (ported from WinNUT-Client-RS `start_background_polling`).

use crate::models::UpsData;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StopAction {
    #[default]
    Shutdown,
    Hibernate,
    Sleep,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownConfig {
    pub enabled: bool,
    /// Trigger when `battery.charge` drops below this percentage.
    pub battery_threshold: u32,
    /// Trigger when `battery.runtime` drops below this many seconds.
    pub runtime_threshold: u32,
    pub stop_type: StopAction,
    /// Countdown before the action runs; the user can cancel during it.
    pub delay_seconds: u64,
    /// FSD counts on line power too (NUT's behaviour); off: only on battery.
    pub trust_fsd: bool,
}

impl Default for ShutdownConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            battery_threshold: 30,
            runtime_threshold: 120,
            stop_type: StopAction::Shutdown,
            delay_seconds: 15,
            trust_fsd: false,
        }
    }
}

/// What the caller has to do after one poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Nothing to do.
    Idle,
    /// Conditions are critical; show / update the countdown (seconds remaining).
    Warn(u64),
    /// Countdown reached zero: run the action now.
    Execute(StopAction),
    /// Power came back (or charge recovered) while a countdown was running.
    Cancelled,
}

#[derive(Debug, Default)]
pub struct ShutdownTracker {
    pending: bool,
    remaining: u64,
    action: StopAction,
    /// Set by the user ("Cancel" in the toast). Suppresses re-triggering until conditions
    /// clear once, so a cancelled shutdown does not restart on the next poll.
    user_aborted: bool,
}

impl ShutdownTracker {
    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    /// User pressed "Cancel".
    pub fn abort(&mut self) {
        if self.pending {
            self.pending = false;
            self.user_aborted = true;
        }
    }

    /// Critical: the server forces a shutdown (FSD), or the UPS is on battery and the
    /// charge or runtime is below its threshold (a low charge while charging on line power
    /// after an outage is not critical).
    pub fn is_critical(cfg: &ShutdownConfig, data: &UpsData) -> bool {
        let flag = |f: &str| data.status.split_whitespace().any(|w| w == f);
        if flag("FSD") && (cfg.trust_fsd || flag("OB")) {
            return true;
        }
        if !flag("OB") {
            return false;
        }
        if flag("LB") {
            return true;
        }
        let charge = data.battery_charge.unwrap_or(100.0);
        let runtime = data.battery_runtime.unwrap_or(f64::MAX);
        charge < cfg.battery_threshold as f64 || runtime < cfg.runtime_threshold as f64
    }

    /// Feeds one poll result. `interval_secs` is the polling interval.
    pub fn evaluate(&mut self, cfg: &ShutdownConfig, data: &UpsData, interval_secs: u64) -> Decision {
        if !cfg.enabled {
            return if std::mem::take(&mut self.pending) {
                Decision::Cancelled
            } else {
                Decision::Idle
            };
        }
        if !Self::is_critical(cfg, data) {
            self.user_aborted = false;
            if self.pending {
                self.pending = false;
                return Decision::Cancelled;
            }
            return Decision::Idle;
        }
        if self.user_aborted {
            return Decision::Idle;
        }
        if !self.pending {
            self.pending = true;
            self.remaining = cfg.delay_seconds;
            self.action = cfg.stop_type;
        }
        if self.remaining == 0 {
            self.pending = false;
            return Decision::Execute(self.action);
        }
        let shown = self.remaining;
        self.remaining = self.remaining.saturating_sub(interval_secs.max(1));
        Decision::Warn(shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ups(charge: f64, runtime: f64) -> UpsData {
        UpsData {
            status: "OB".into(),
            battery_charge: Some(charge),
            battery_runtime: Some(runtime),
            ..Default::default()
        }
    }

    fn cfg() -> ShutdownConfig {
        ShutdownConfig {
            enabled: true,
            delay_seconds: 3,
            ..Default::default()
        }
    }

    #[test]
    fn counts_down_and_executes() {
        let mut t = ShutdownTracker::default();
        let c = cfg();
        assert_eq!(t.evaluate(&c, &ups(20.0, 900.0), 1), Decision::Warn(3));
        assert_eq!(t.evaluate(&c, &ups(19.0, 900.0), 1), Decision::Warn(2));
        assert_eq!(t.evaluate(&c, &ups(19.0, 900.0), 1), Decision::Warn(1));
        assert_eq!(
            t.evaluate(&c, &ups(19.0, 900.0), 1),
            Decision::Execute(StopAction::Shutdown)
        );
    }

    #[test]
    fn runtime_threshold_triggers() {
        let mut t = ShutdownTracker::default();
        assert_eq!(t.evaluate(&cfg(), &ups(90.0, 60.0), 1), Decision::Warn(3));
    }

    #[test]
    fn power_restored_cancels() {
        let mut t = ShutdownTracker::default();
        let c = cfg();
        t.evaluate(&c, &ups(20.0, 900.0), 1);
        assert_eq!(t.evaluate(&c, &ups(80.0, 900.0), 1), Decision::Cancelled);
        assert!(!t.is_pending());
    }

    #[test]
    fn user_abort_holds_until_conditions_clear() {
        let mut t = ShutdownTracker::default();
        let c = cfg();
        t.evaluate(&c, &ups(20.0, 900.0), 1);
        t.abort();
        assert_eq!(t.evaluate(&c, &ups(18.0, 900.0), 1), Decision::Idle);
        assert_eq!(t.evaluate(&c, &ups(90.0, 900.0), 1), Decision::Idle);
        assert_eq!(t.evaluate(&c, &ups(18.0, 900.0), 1), Decision::Warn(3));
    }

    #[test]
    fn only_on_battery() {
        let mut t = ShutdownTracker::default();
        let mut d = ups(10.0, 30.0);
        d.status = "OL CHRG".into();
        assert_eq!(t.evaluate(&cfg(), &d, 1), Decision::Idle, "recharging after an outage");
        d.status = "OB LB".into();
        d.battery_charge = Some(80.0);
        d.battery_runtime = Some(3000.0);
        assert_eq!(t.evaluate(&cfg(), &d, 1), Decision::Warn(3), "the UPS says low battery");
        let mut t = ShutdownTracker::default();
        d.status = "OL FSD".into();
        // Not trusted: FSD on line power is ignored, on battery it still counts.
        let untrusting = ShutdownConfig {
            trust_fsd: false,
            ..cfg()
        };
        assert!(!ShutdownTracker::is_critical(&untrusting, &d));
        let mut ob = d.clone();
        ob.status = "OB FSD".into();
        assert!(ShutdownTracker::is_critical(&untrusting, &ob));
        // Trusted (not the default): FSD on line power counts too.
        let trusting = ShutdownConfig {
            trust_fsd: true,
            ..cfg()
        };
        assert_eq!(t.evaluate(&trusting, &d, 1), Decision::Warn(3), "forced shutdown");
    }

    #[test]
    fn missing_values_are_not_critical() {
        let mut t = ShutdownTracker::default();
        let d = UpsData {
            status: "OL".into(),
            ..Default::default()
        };
        assert_eq!(t.evaluate(&cfg(), &d, 1), Decision::Idle);
    }
}
