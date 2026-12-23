//! When the control interrupt may feed the hardware watchdog.
//!
//! The interrupt enforces the protection itself, right before it asks
//! [`MainLoopHeartbeat`]. If the interrupt stops, nothing feeds the watchdog,
//! the chip resets, and the relay loses its drive. This type covers the other
//! half: a main loop that no longer runs leaves a protected plug that no
//! longer obeys the network, so it is restarted as well.

/// Longest accepted silence of the main loop with the relay open.
///
/// Network Steering, joining and rejoining block it for tens of seconds.
pub const MAX_SILENCE_RELAY_OPEN_MS: u32 = 180_000;
/// The same with the relay closed: a powered load should be back in remote
/// reach sooner. One join attempt may take two channel scans (4.5 s), about
/// 6 s for every parent that never sends the network key, and 32 s of
/// `Device_annce` retries, so a minute would reset a healthy plug.
pub const MAX_SILENCE_RELAY_CLOSED_MS: u32 = 120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MainLoopHeartbeat {
    last_pass_ms: u32,
    expired: bool,
}

impl MainLoopHeartbeat {
    pub const fn new(now_ms: u32) -> Self {
        Self {
            last_pass_ms: now_ms,
            expired: false,
        }
    }

    /// The main loop completed a pass.
    pub const fn note(&mut self, now_ms: u32) {
        self.last_pass_ms = now_ms;
    }

    /// Whether to feed the watchdog now. Expiry is final: a late pass must not
    /// revive a loop that already missed its bound.
    pub const fn may_feed(&mut self, now_ms: u32, relay_on: bool) -> bool {
        let limit_ms = if relay_on {
            MAX_SILENCE_RELAY_CLOSED_MS
        } else {
            MAX_SILENCE_RELAY_OPEN_MS
        };
        if now_ms.wrapping_sub(self.last_pass_ms) >= limit_ms {
            self.expired = true;
        }
        !self.expired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_relay_shortens_the_accepted_silence() {
        let mut heartbeat = MainLoopHeartbeat::new(0);
        assert!(heartbeat.may_feed(MAX_SILENCE_RELAY_CLOSED_MS - 1, true));
        assert!(heartbeat.may_feed(MAX_SILENCE_RELAY_OPEN_MS - 1, false));
        assert!(!heartbeat.may_feed(MAX_SILENCE_RELAY_OPEN_MS, false));

        let mut heartbeat = MainLoopHeartbeat::new(0);
        assert!(!heartbeat.may_feed(MAX_SILENCE_RELAY_CLOSED_MS, true));
    }

    #[test]
    fn a_late_pass_does_not_revive_an_expired_loop() {
        let mut heartbeat = MainLoopHeartbeat::new(0);
        assert!(!heartbeat.may_feed(MAX_SILENCE_RELAY_OPEN_MS, false));
        heartbeat.note(MAX_SILENCE_RELAY_OPEN_MS);
        assert!(!heartbeat.may_feed(MAX_SILENCE_RELAY_OPEN_MS + 1, false));
    }

    #[test]
    fn the_silence_survives_a_clock_wrap() {
        let mut heartbeat = MainLoopHeartbeat::new(u32::MAX - 100);
        assert!(heartbeat.may_feed(MAX_SILENCE_RELAY_CLOSED_MS - 200, true));
        assert!(!heartbeat.may_feed(MAX_SILENCE_RELAY_CLOSED_MS, true));
    }
}
