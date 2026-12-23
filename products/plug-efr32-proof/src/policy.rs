//! Bounded always-on scheduling.

use router_app::RouterPolicy;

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
    fn end_device_policy_is_bounded() {
        assert!(ALWAYS_ON_END_DEVICE_POLICY.is_valid());
        assert_eq!(ALWAYS_ON_END_DEVICE_POLICY.max_receive_slice_us, 20_000);
        assert_eq!(ALWAYS_ON_END_DEVICE_POLICY.secure_rejoin_failure_limit, 0);
    }
}
