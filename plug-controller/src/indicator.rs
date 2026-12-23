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

#[cfg(test)]
mod tests {
    use super::*;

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
