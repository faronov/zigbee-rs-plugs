//! Is a checksum-valid frame a live, self-consistent measurement?
//!
//! The checksum only proves the transfer. A chip whose registers are stuck, or
//! whose current channel is dead, still sends valid frames, and protection
//! limits never trigger on them. These checks use what cannot be true on a
//! working meter:
//!
//! - real power above the apparent power `V * I`;
//! - power reported while the chip flags "no load";
//! - no mains frequency, although the plug is powered from the mains;
//! - an energy counter that stands still under load;
//! - a frame identical to the previous ones in every register. The voltage
//!   register resolves 63 uV, so it moves on a live supply even at zero load.
//!
//! A steady load, and no load at all, are valid for any length of time.

use crate::{Calibration, Measurement, RawFrame};

/// Accepted mains period in the chip's microsecond units: 45 to 65 Hz.
const PERIOD_RANGE: core::ops::RangeInclusive<u16> = 15_384..=22_222;
/// Tolerance on `V * I`: gain errors of three channels, and the current
/// register's noise near zero.
const APPARENT_TOLERANCE_PERCENT: u64 = 125;
const POWER_FLOOR_MW: u32 = 10_000;
/// Energy the counter may miss before it counts as stopped, in counter steps.
const STALLED_COUNTS: u64 = 5;
/// Consecutive identical frames that mean the registers are frozen.
pub const FROZEN_FRAMES: u8 = 8;
/// Status bit: the chip sees no load and forces power and current to zero.
const STATUS_NO_LOAD: u8 = 1 << 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Implausible {
    PowerAboveApparent,
    PowerWithoutLoad,
    Frequency,
    EnergyStalled,
    Frozen,
}

/// Checks consecutive frames of one meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plausibility {
    previous: Option<Previous>,
    identical: u8,
    /// Energy since the counter last moved, in microjoules (mW * ms).
    uncounted_uj: u64,
    stalled_uj: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Previous {
    frame: RawFrame,
    power_mw: u32,
    at_ms: u32,
}

impl Plausibility {
    pub const fn new(calibration: Calibration) -> Self {
        // One kWh is 3.6e12 microjoules.
        let count_uj = 3_600_000_000_000 / calibration.energy_counts_per_kwh as u64;
        Self {
            previous: None,
            identical: 0,
            uncounted_uj: 0,
            stalled_uj: count_uj * STALLED_COUNTS,
        }
    }

    pub fn check(
        &mut self,
        now_ms: u32,
        frame: RawFrame,
        measurement: Measurement,
    ) -> Result<(), Implausible> {
        let power_mw = measurement.active_power_mw.unsigned_abs();
        // History first, so an implausible frame still counts towards it.
        let previous = self.previous.replace(Previous {
            frame,
            power_mw,
            at_ms: now_ms,
        });
        if let Some(previous) = previous {
            self.identical = if previous.frame == frame {
                self.identical.saturating_add(1)
            } else {
                0
            };
            if previous.frame.energy_counter == frame.energy_counter {
                // The lower of both powers: a load that switched in between
                // is never overestimated.
                let elapsed_ms = now_ms.wrapping_sub(previous.at_ms);
                self.uncounted_uj = self.uncounted_uj.saturating_add(
                    u64::from(power_mw.min(previous.power_mw)) * u64::from(elapsed_ms),
                );
            } else {
                self.uncounted_uj = 0;
            }
        }

        if !PERIOD_RANGE.contains(&frame.frequency_period) {
            return Err(Implausible::Frequency);
        }
        if power_mw > POWER_FLOOR_MW {
            if frame.status & STATUS_NO_LOAD != 0 {
                return Err(Implausible::PowerWithoutLoad);
            }
            // P * 1000 * 100 <= (V * I) * percent, both in units of 1e-8 W.
            let apparent = u64::from(measurement.voltage_mv) * u64::from(measurement.current_ma);
            if u64::from(power_mw - POWER_FLOOR_MW) * 100_000
                > apparent.saturating_mul(APPARENT_TOLERANCE_PERCENT)
            {
                return Err(Implausible::PowerAboveApparent);
            }
        }
        if self.uncounted_uj > self.stalled_uj {
            return Err(Implausible::EnergyStalled);
        }
        if self.identical >= FROZEN_FRAMES - 1 {
            return Err(Implausible::Frozen);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALIBRATION: Calibration = Calibration::common_reference_board();

    /// Frames of a working meter at 1 Hz: the voltage moves by a few LSB and
    /// the counter follows the power.
    struct Meter {
        check: Plausibility,
        now_ms: u32,
        frames: u32,
        energy_uj: u64,
    }

    impl Meter {
        fn new() -> Self {
            Self {
                check: Plausibility::new(CALIBRATION),
                now_ms: 0,
                frames: 0,
                energy_uj: 0,
            }
        }

        fn frame(&mut self, amps_ma: u32, watts: i32) -> RawFrame {
            self.now_ms += 1_000;
            self.frames += 1;
            self.energy_uj += u64::from(watts.unsigned_abs()) * 1_000_000;
            RawFrame {
                current_rms: (u64::from(amps_ma) * 251_066 / 1_000) as u32,
                voltage_rms: 15_883 * 230 + self.frames % 7,
                current_fast_rms: 0,
                active_power: watts * 623,
                energy_counter: (self.energy_uj * 5_347 / 3_600_000_000_000) as u32,
                frequency_period: 20_000,
                status: if watts == 0 { STATUS_NO_LOAD } else { 0 },
            }
        }

        fn judge(&mut self, frame: RawFrame) -> Result<(), Implausible> {
            self.check.check(
                self.now_ms,
                frame,
                Measurement::from_raw(frame, CALIBRATION),
            )
        }
    }

    #[test]
    fn steady_loads_of_any_size_and_no_load_stay_valid_for_an_hour() {
        // Milliamps and watts, including a mostly reactive load and feed-in.
        for (amps, watts) in [
            (0, 0),
            (10, 1),
            (60, 9),
            (440, 100),
            (10_000, 2_300),
            (16_000, 3_680),
            (5_000, 100),
            (2_000, -450),
        ] {
            let mut meter = Meter::new();
            for _ in 0..3_600 {
                let frame = meter.frame(amps, watts);
                assert_eq!(meter.judge(frame), Ok(()), "{amps} mA {watts} W");
            }
        }
    }

    #[test]
    fn loads_that_switch_every_second_stay_valid() {
        let mut meter = Meter::new();
        for second in 0..600 {
            let on = second % 2 == 0;
            let frame = meter.frame(if on { 12_000 } else { 0 }, if on { 2_700 } else { 0 });
            assert_eq!(meter.judge(frame), Ok(()));
        }
    }

    #[test]
    fn power_without_current_is_contradictory() {
        let mut meter = Meter::new();
        let mut frame = meter.frame(0, 1_000);
        assert_eq!(meter.judge(frame), Err(Implausible::PowerAboveApparent));
        frame.current_rms = 251_066 * 5;
        frame.status = STATUS_NO_LOAD;
        assert_eq!(meter.judge(frame), Err(Implausible::PowerWithoutLoad));
    }

    #[test]
    fn a_missing_mains_frequency_is_rejected() {
        let mut meter = Meter::new();
        for period in [0, 15_000, 23_000, u16::MAX] {
            let mut frame = meter.frame(0, 0);
            frame.frequency_period = period;
            assert_eq!(meter.judge(frame), Err(Implausible::Frequency));
        }
    }

    #[test]
    fn a_counter_that_stands_still_under_load_is_found() {
        // (watts, seconds after which it must be reported)
        for (watts, limit) in [(3_600, 3), (1_000, 6), (100, 40)] {
            let mut meter = Meter::new();
            let found = (0..limit).any(|_| {
                let mut frame = meter.frame(watts as u32 * 1_000 / 230, watts);
                frame.energy_counter = 42;
                meter.judge(frame) == Err(Implausible::EnergyStalled)
            });
            assert!(found, "{watts} W");
        }
    }

    #[test]
    fn frozen_registers_are_found_with_and_without_load() {
        for (amps, watts) in [(0, 0), (4_348, 1_000)] {
            let mut meter = Meter::new();
            let frozen = meter.frame(amps, watts);
            assert_eq!(meter.judge(frozen), Ok(()));
            let mut rejected_at = None;
            for index in 1..20 {
                meter.now_ms += 1_000;
                if meter.judge(frozen).is_err() {
                    rejected_at = Some(index);
                    break;
                }
            }
            assert!(rejected_at.unwrap() < u32::from(FROZEN_FRAMES));
        }
    }

    #[test]
    fn a_recovered_meter_is_valid_again() {
        let mut meter = Meter::new();
        let frozen = meter.frame(0, 0);
        for _ in 0..12 {
            meter.now_ms += 1_000;
            let _ = meter.judge(frozen);
        }
        let live = meter.frame(0, 0);
        assert_eq!(meter.judge(live), Ok(()));
    }
}
