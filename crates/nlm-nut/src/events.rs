//! Maps `ups.status` transitions to user-facing events (from WinNUT-Client-RS
//! `useNotifications`). Status flags are compared as whole words, so "OL CHRG" → "OB DISCHRG"
//! is still a power loss.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsEvent {
    PowerLost,
    PowerRestored,
    LowBattery,
    ReplaceBattery,
    ForcedShutdown,
    /// Any other status change.
    Changed,
}

fn has(status: &str, flag: &str) -> bool {
    status.split_whitespace().any(|w| w == flag)
}

/// Returns the events raised by a status change, most important first. Empty when equal.
pub fn transition(from: &str, to: &str) -> Vec<UpsEvent> {
    if from.split_whitespace().eq(to.split_whitespace()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if has(to, "FSD") && !has(from, "FSD") {
        out.push(UpsEvent::ForcedShutdown);
    }
    if has(to, "LB") && !has(from, "LB") {
        out.push(UpsEvent::LowBattery);
    }
    if has(from, "OL") && has(to, "OB") {
        out.push(UpsEvent::PowerLost);
    }
    if has(from, "OB") && has(to, "OL") {
        out.push(UpsEvent::PowerRestored);
    }
    if has(to, "RB") && !has(from, "RB") {
        out.push(UpsEvent::ReplaceBattery);
    }
    if out.is_empty() {
        out.push(UpsEvent::Changed);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions() {
        assert_eq!(transition("OL CHRG", "OB DISCHRG"), vec![UpsEvent::PowerLost]);
        assert_eq!(transition("OB", "OL CHRG"), vec![UpsEvent::PowerRestored]);
        assert_eq!(transition("OB DISCHRG", "OB DISCHRG LB"), vec![UpsEvent::LowBattery]);
        assert_eq!(transition("OL", "OL"), vec![]);
        assert_eq!(transition("OL", "OL CHRG"), vec![UpsEvent::Changed]);
    }
}
