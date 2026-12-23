//! Hardware-independent smart-plug behavior.

#![no_std]

mod guard;

pub use guard::{
    CLOSE_WAIT_MS, Fault, METER_SILENCE_MS, RESTORE_WAIT_MS, Reading, RetainedMark, SAFE_READINGS,
    SETTLED_MS, SafetyGuard, StartupCause,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ElectricalSample {
    pub voltage_mv: u32,
    pub current_ma: u32,
    pub active_power_mw: i32,
    pub frequency_millihz: Option<u32>,
    pub total_energy_uwh: u64,
}

impl ElectricalSample {
    pub const fn total_energy_wh(self) -> u64 {
        self.total_energy_uwh / 1_000_000
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtectionConfig {
    /// Zero disables the lower-voltage threshold.
    pub min_voltage_mv: u32,
    /// Zero disables the upper-voltage threshold.
    pub max_voltage_mv: u32,
    /// Zero disables current protection.
    pub max_current_ma: u32,
    /// Zero disables power protection.
    pub max_power_mw: u32,
    /// Time a limit may stay exceeded before the relay opens.
    pub trip_delay_ms: u32,
}

/// Rated current of a CEE 7 plug and socket. No product may trip later.
pub const RATED_CURRENT_MA: u32 = 16_000;

impl ProtectionConfig {
    pub const DEFAULT: Self = Self {
        min_voltage_mv: 180_000,
        // Above the 253 V an EN 50160 supply may reach.
        max_voltage_mv: 260_000,
        max_current_ma: RATED_CURRENT_MA,
        max_power_mw: 3_680_000,
        trip_delay_ms: 5_000,
    };

    /// Whether over-current protection is enabled at or below the plug's
    /// rating. Every product asserts this at compile time.
    pub const fn is_within_rating(&self) -> bool {
        self.max_current_ma != 0 && self.max_current_ma <= RATED_CURRENT_MA
    }

    /// The limit `reading` exceeds, if any.
    ///
    /// Every limit is checked, and under-voltage comes last: a heavy load that
    /// pulls the supply down is an overload first.
    pub const fn violation(&self, reading: Reading) -> Option<Fault> {
        if self.max_current_ma != 0 && reading.current_ma > self.max_current_ma {
            return Some(Fault::OverCurrent);
        }
        if self.max_power_mw != 0 && reading.active_power_mw.unsigned_abs() > self.max_power_mw {
            return Some(Fault::OverPower);
        }
        if self.max_voltage_mv != 0 && reading.voltage_mv > self.max_voltage_mv {
            return Some(Fault::OverVoltage);
        }
        if self.min_voltage_mv != 0 && reading.voltage_mv < self.min_voltage_mv {
            return Some(Fault::UnderVoltage);
        }
        None
    }
}

impl Default for ProtectionConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Extends a wrapping hardware tick counter into a wrapping millisecond clock.
///
/// Call [`Self::update`] at least once per full wrap of the source counter.
/// The fractional-tick remainder is retained, so repeated sub-millisecond
/// updates do not accumulate truncation drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickMillis {
    ticks_per_ms: u32,
    last_ticks: u32,
    remainder_ticks: u32,
    millis: u32,
}

impl TickMillis {
    /// Power of two, so the compiler shifts.
    const SHORT_GAP_MS: u32 = 64;

    pub const fn new(ticks_per_ms: u32, initial_ticks: u32) -> Option<Self> {
        if ticks_per_ms == 0 {
            return None;
        }
        Some(Self {
            ticks_per_ms,
            last_ticks: initial_ticks,
            remainder_ticks: 0,
            millis: 0,
        })
    }

    pub const fn millis(&self) -> u32 {
        self.millis
    }

    pub fn update(&mut self, ticks: u32) -> u32 {
        let elapsed_ticks = ticks.wrapping_sub(self.last_ticks);
        self.last_ticks = ticks;

        // The usual case, a call every few milliseconds, does not divide.
        if elapsed_ticks / Self::SHORT_GAP_MS <= self.ticks_per_ms
            && let Some(mut remainder) = self.remainder_ticks.checked_add(elapsed_ticks)
        {
            while remainder >= self.ticks_per_ms {
                remainder -= self.ticks_per_ms;
                self.millis = self.millis.wrapping_add(1);
            }
            self.remainder_ticks = remainder;
            return self.millis;
        }

        let total_ticks = u64::from(self.remainder_ticks) + u64::from(elapsed_ticks);
        let ticks_per_ms = u64::from(self.ticks_per_ms);
        let elapsed_ms = total_ticks / ticks_per_ms;
        self.remainder_ticks = (total_ticks % ticks_per_ms) as u32;
        self.millis = self.millis.wrapping_add(elapsed_ms as u32);
        self.millis
    }
}

/// CRC-32 (IEEE 802.3), without a table.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_current_protection_must_stay_within_the_rating() {
        assert!(ProtectionConfig::DEFAULT.is_within_rating());
        for max_current_ma in [0, RATED_CURRENT_MA + 1] {
            assert!(
                !ProtectionConfig {
                    max_current_ma,
                    ..ProtectionConfig::DEFAULT
                }
                .is_within_rating()
            );
        }
    }

    #[test]
    fn a_healthy_supply_never_violates_the_voltage_limits() {
        // EN 50160: 230 V within 10 %.
        for voltage_mv in [207_000, 230_000, 253_000, 260_000] {
            let reading = Reading {
                voltage_mv,
                current_ma: 0,
                active_power_mw: 0,
                suspect: false,
            };
            assert_eq!(ProtectionConfig::DEFAULT.violation(reading), None);
        }
    }

    #[test]
    fn feed_in_counts_towards_the_power_limit() {
        let reading = Reading {
            voltage_mv: 230_000,
            current_ma: 15_900,
            active_power_mw: -3_700_000,
            suspect: false,
        };
        assert_eq!(
            ProtectionConfig::DEFAULT.violation(reading),
            Some(Fault::OverPower)
        );
    }

    #[test]
    fn tick_millis_preserves_fractional_ticks() {
        let mut clock = TickMillis::new(1_000, 100).unwrap();
        assert_eq!(clock.update(600), 0);
        assert_eq!(clock.update(1_099), 0);
        assert_eq!(clock.update(1_100), 1);
        assert_eq!(clock.millis(), 1);
    }

    #[test]
    fn tick_millis_agrees_for_short_and_long_gaps() {
        let mut stepped = TickMillis::new(24_000, 5).unwrap();
        let mut ticks = 5u32;
        for _ in 0..1_000 {
            ticks = ticks.wrapping_add(250_123);
            stepped.update(ticks);
        }
        let mut at_once = TickMillis::new(24_000, 5).unwrap();
        assert_eq!(at_once.update(ticks), stepped.millis());
        assert_eq!(at_once, stepped);
    }

    #[test]
    fn tick_millis_extends_a_wrapping_source_counter() {
        let initial = u32::MAX - 12_000;
        let mut clock = TickMillis::new(24_000, initial).unwrap();
        assert_eq!(clock.update(11_999), 1);
        assert_eq!(clock.update(35_999), 2);
    }

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn an_overload_is_not_hidden_by_a_sagging_supply() {
        let reading = |current_ma, active_power_mw| Reading {
            voltage_mv: 170_000,
            current_ma,
            active_power_mw,
            suspect: false,
        };
        for (reading, fault) in [
            (reading(20_000, 3_000_000), Fault::OverCurrent),
            (reading(15_000, 3_700_000), Fault::OverPower),
            (reading(15_000, 2_500_000), Fault::UnderVoltage),
        ] {
            assert_eq!(ProtectionConfig::DEFAULT.violation(reading), Some(fault));
        }
    }
}
