//! Network-status LED policy shared by every plug board.

/// Network state shown by the dedicated status LED.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkStatus {
    /// No active steering attempt and no joined network.
    Offline,
    /// Network steering/rejoin is in progress.
    Searching,
    /// The device is joined and servicing Zigbee traffic.
    Joined,
    /// A latched fault, a dead meter, or an error that stopped the app.
    Fault,
}

/// Resolve the logical LED state at `now_ms`.
///
/// Searching blinks at about 1 Hz; 512 ms per phase needs no division in the
/// control interrupt. Offline is dark and
/// Joined follows the relay, matching Tuya `backlight_mode = LightWhenOn`.
/// Fault remains solid to preserve the fail-closed diagnostic indication.
pub const fn status_led_on(status: NetworkStatus, relay_on: bool, now_ms: u32) -> bool {
    match status {
        NetworkStatus::Offline => false,
        NetworkStatus::Searching => (now_ms >> 9) & 1 == 0,
        NetworkStatus::Joined => relay_on,
        NetworkStatus::Fault => true,
    }
}

/// Why the plug stopped before anything ran. It stays like this until it is
/// plugged in again, with the relay open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashStop {
    /// Nobody knows how this flash chip locks its sectors.
    UnknownChip,
    /// The chip did not unlock the sectors this firmware stores in.
    Locked,
}

impl FlashStop {
    /// Two or three short flashes, then a pause. No other state looks like this.
    pub const fn led_on(self, now_ms: u32) -> bool {
        let flashes = match self {
            Self::UnknownChip => 2,
            Self::Locked => 3,
        };
        let phase = (now_ms >> 8) & 7;
        phase & 1 == 0 && phase >> 1 < flashes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flash_stop_is_told_by_its_number_of_flashes() {
        for (stop, flashes) in [(FlashStop::UnknownChip, 2), (FlashStop::Locked, 3)] {
            let mut last_ms = 0;
            let mut pauses = 0;
            let mut starts = 0;
            for now_ms in 1..=4 * 2_048 {
                if stop.led_on(now_ms) {
                    if !stop.led_on(now_ms - 1) {
                        starts += 1;
                        pauses += usize::from(now_ms - last_ms >= 768);
                    }
                    last_ms = now_ms;
                }
            }
            assert_eq!((starts, pauses), (4 * flashes, 4));
        }
    }

    #[test]
    fn offline_is_dark_and_joined_follows_relay() {
        assert!(!status_led_on(NetworkStatus::Offline, false, 0));
        assert!(!status_led_on(NetworkStatus::Offline, true, 10_000));
        assert!(!status_led_on(NetworkStatus::Joined, false, 0));
        assert!(status_led_on(NetworkStatus::Joined, true, 10_000));
    }

    #[test]
    fn searching_blinks_at_about_one_hertz() {
        for (now_ms, on) in [
            (0, true),
            (511, true),
            (512, false),
            (1_023, false),
            (1_024, true),
        ] {
            for relay_on in [false, true] {
                assert_eq!(
                    status_led_on(NetworkStatus::Searching, relay_on, now_ms),
                    on
                );
            }
        }
    }
}
