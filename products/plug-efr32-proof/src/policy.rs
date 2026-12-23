//! Bounded always-on scheduling and local-control timing.

use router_app::RouterPolicy;

pub const BUTTON_DEBOUNCE_MS: u32 = 30;
pub const FACTORY_RESET_HOLD_MS: u32 = 4_000;

/// The core defaults with a slower first join retry. As in the core, failed
/// secured rejoins never discard the network on their own: only a Leave or a
/// user reset does.
pub static ALWAYS_ON_END_DEVICE_POLICY: RouterPolicy = RouterPolicy {
    join_retry_initial_ms: 15_000,
    ..RouterPolicy::DEFAULT
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_device_policy_and_stock_local_timings_are_bounded() {
        assert!(ALWAYS_ON_END_DEVICE_POLICY.is_valid());
        assert_eq!(ALWAYS_ON_END_DEVICE_POLICY.max_receive_slice_us, 20_000);
        assert_eq!(ALWAYS_ON_END_DEVICE_POLICY.secure_rejoin_failure_limit, 0);
        assert_eq!(BUTTON_DEBOUNCE_MS, 30);
        assert_eq!(FACTORY_RESET_HOLD_MS, 4_000);
    }
}
