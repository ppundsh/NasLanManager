//! History sampling ("Digital Observer" strategy from WinNUT-Client-RS): store a sample on a
//! status change, a fast input-voltage change (> 0.5 V/s), a load change > 5 %, a charge change
//! > 2 %, and otherwise every 10 minutes as a heartbeat.

use crate::models::UpsData;

pub const HEARTBEAT_SECS: f64 = 600.0;
pub const VOLTAGE_VELOCITY: f64 = 0.5;
pub const LOAD_DELTA: f64 = 5.0;
pub const CHARGE_DELTA: f64 = 2.0;
/// Days of history kept by default.
pub const RETENTION_DAYS: u64 = 365;

#[derive(Default)]
pub struct HistorySampler {
    last: Option<(f64, UpsData)>,
}

impl HistorySampler {
    /// Returns true when `data` (observed at `now_secs`) should be stored. Call
    /// [`HistorySampler::stored`] after a successful write.
    pub fn should_store(&self, now_secs: f64, data: &UpsData) -> bool {
        let Some((at, last)) = &self.last else { return true };
        if now_secs - at >= HEARTBEAT_SECS || last.status != data.status {
            return true;
        }
        let dt = (now_secs - at).max(1.0);
        let v = (data.input_voltage.unwrap_or(0.0) - last.input_voltage.unwrap_or(0.0)).abs() / dt;
        let load = (data.ups_load.unwrap_or(0.0) - last.ups_load.unwrap_or(0.0)).abs();
        let charge = (data.battery_charge.unwrap_or(0.0) - last.battery_charge.unwrap_or(0.0)).abs();
        v > VOLTAGE_VELOCITY || load > LOAD_DELTA || charge > CHARGE_DELTA
    }

    pub fn stored(&mut self, now_secs: f64, data: &UpsData) {
        self.last = Some((now_secs, data.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(status: &str, v: f64, load: f64, charge: f64) -> UpsData {
        UpsData {
            status: status.into(),
            input_voltage: Some(v),
            ups_load: Some(load),
            battery_charge: Some(charge),
            ..Default::default()
        }
    }

    #[test]
    fn sampling_rules() {
        let mut s = HistorySampler::default();
        let base = d("OL", 230.0, 20.0, 100.0);
        assert!(s.should_store(0.0, &base));
        s.stored(0.0, &base);
        assert!(!s.should_store(10.0, &d("OL", 231.0, 21.0, 100.0)));
        assert!(s.should_store(10.0, &d("OB", 230.0, 20.0, 100.0)));
        assert!(s.should_store(2.0, &d("OL", 232.0, 20.0, 100.0)));
        assert!(s.should_store(10.0, &d("OL", 230.0, 26.0, 100.0)));
        assert!(s.should_store(10.0, &d("OL", 230.0, 20.0, 97.0)));
        assert!(s.should_store(600.0, &base));
    }
}
