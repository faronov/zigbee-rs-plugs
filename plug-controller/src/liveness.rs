//! Watchdog feeding policy.
//!
//! A hardware watchdog only protects the load if it is fed by the code that
//! protects the load. The platform's periodic control interrupt feeds it, and
//! only while the main loop keeps completing safety passes: one meter service
//! followed by the protection evaluation and the relay reconciliation.
//!
//! The two failures this separates:
//!
//! - the interrupt stops: nothing feeds the watchdog, the chip resets, and the
//!   relay loses its drive;
//! - the main loop stops: the interrupt's meter deadline opens the relay
//!   within seconds, and [`SafetyHeartbeat`] stops the feeding once the pass
//!   is overdue, so the plug restarts instead of staying dead.

/// Longest accepted gap between two safety passes.
///
/// Network Steering, rejoin and scans block the main loop for tens of
/// seconds. The relay is already open by then (the meter deadline is far
/// shorter), so this bound only has to be longer than any of them.
pub const MAX_SAFETY_PASS_GAP_MS: u32 = 180_000;

/// Whether the control interrupt may feed the hardware watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyHeartbeat {
    last_pass_ms: u32,
    max_gap_ms: u32,
    expired: bool,
}

impl SafetyHeartbeat {
    pub const fn new(now_ms: u32, max_gap_ms: u32) -> Self {
        Self {
            last_pass_ms: now_ms,
            max_gap_ms,
            expired: false,
        }
    }

    /// One service of the control interrupt. `pass_completed` reports whether
    /// the main loop completed a safety pass since the previous call.
    ///
    /// Expiry is final: a late pass must not revive a loop that already
    /// missed its bound.
    pub fn may_feed(&mut self, now_ms: u32, pass_completed: bool) -> bool {
        if now_ms.wrapping_sub(self.last_pass_ms) >= self.max_gap_ms {
            self.expired = true;
        } else if pass_completed {
            self.last_pass_ms = now_ms;
        }
        !self.expired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feeding_needs_recurring_safety_passes() {
        let mut heartbeat = SafetyHeartbeat::new(0, 1_000);
        assert!(heartbeat.may_feed(999, true));
        assert!(heartbeat.may_feed(1_998, false));
        assert!(!heartbeat.may_feed(1_999, false));
    }

    #[test]
    fn a_late_pass_does_not_revive_an_expired_loop() {
        let mut heartbeat = SafetyHeartbeat::new(0, 1_000);
        assert!(!heartbeat.may_feed(1_000, true));
        assert!(!heartbeat.may_feed(1_001, true));
    }

    #[test]
    fn the_gap_survives_a_clock_wrap() {
        let mut heartbeat = SafetyHeartbeat::new(u32::MAX - 100, 1_000);
        assert!(heartbeat.may_feed(100, true));
        assert!(heartbeat.may_feed(1_099, false));
        assert!(!heartbeat.may_feed(1_100, false));
    }
}
