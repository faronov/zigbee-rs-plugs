//! Is a checksum-valid frame a live, self-consistent measurement?
//!
//! The checksum only proves the transfer. A chip whose registers are stuck, or
//! that lost its current channel, still sends valid frames, and protection
//! limits never trigger on them. [`Plausibility`] looks for what cannot be true
//! on a working meter:
//!
//! - real power above the apparent power `V * I`;
//! - power reported while the chip flags "no load";
//! - no mains frequency, although the plug is powered from the mains;
//! - a fast current far above the RMS current, again and again, while the RMS
//!   current never shows that load;
//! - a frame identical to the previous ones in every register. The voltage
//!   register resolves 63 uV, so it moves on a live supply even at zero load.
//!
//! The last two can also be chance: an inrush, or a load that switched on just
//! before the frame. Such a frame is a [`Verdict::Suspect`] until there are
//! enough of them. A frame without load proves nothing about the current channel
//! and does not clear it: a thermostat would hide a dead channel for ever.
//!
//! The energy counter is not compared with the measured power. One power sample
//! a second says nothing about a load that switches in between: a healthy 2 kW
//! heater that runs 0.4 s in every 2 s can read 0 W in every frame.

use crate::link::REQUEST_INTERVAL_MS;
use crate::{COUNTER_MODULUS, Calibration, Measurement, RawFrame};

/// Accepted mains period in the chip's microsecond units: 45 to 65 Hz.
const PERIOD_RANGE: core::ops::RangeInclusive<u16> = 15_384..=22_222;
/// Tolerance on `V * I`: gain errors of three channels, and the current
/// register's noise near zero.
const APPARENT_TOLERANCE_PERCENT: u64 = 125;
const POWER_FLOOR_MW: u32 = 10_000;
/// Consecutive identical frames that mean the registers are frozen.
pub const FROZEN_FRAMES: u8 = 8;
/// Identical frames from which on each is suspect. Two can be chance on a quiet
/// supply. Three is as many as it takes to close the relay.
const SUSPECT_FRAMES: u8 = 3;
/// Status bit: the chip sees no load and forces power and current to zero.
const STATUS_NO_LOAD: u8 = 1 << 1;

/// `I_FAST_RMS` is 0.363 times `I_RMS` for the same current (BL0942 datasheet,
/// fast RMS section).
const FAST_PER_MILLE: u64 = 363;
/// The fast current covers one mains cycle, the RMS current 400 ms. It may be
/// this many times higher, plus the offset, before a frame counts.
const FAST_FACTOR: u64 = 2;
const FAST_OFFSET_MA: u64 = 2_000;
/// Such frames, without a proof in between that the current channel works, that
/// mean it is dead.
pub const FAST_FRAMES: u8 = 5;
/// Time from a frame with such a fast current to the next request: the length
/// of one RMS window. The window that contains the odd cycle has just ended
/// then, and on a working meter the RMS current shows it.
const FOLLOW_UP_MS: u32 = 400;
/// After a second odd frame in a row, and each later one, the interval shrinks
/// by this much from [`REQUEST_INTERVAL_MS`]. A load that takes one mains cycle
/// in ten would otherwise look the same in every frame.
const SHIFT_MS: u32 = 130;
/// The part of the odd fast current that the RMS current has to reach. A single
/// mains cycle, split between two windows, still reaches a sixth.
const PROOF_DIVISOR: u32 = 8;

/// No load behind a household socket uses more. A counter that moved faster
/// was reset or misread.
const POSSIBLE_MW: u64 = 20_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Implausible {
    PowerAboveApparent,
    PowerWithoutLoad,
    Frequency,
    FastCurrent,
    Frozen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Sound,
    /// Possibly true. Good enough to exceed a limit, not to prove that all is
    /// well.
    Suspect,
    /// This frame cannot be true. A single one may be a glitch.
    Contradiction(Implausible),
    /// The meter is broken. This took several frames to find out.
    Broken(Implausible),
}

/// Checks consecutive frames of one meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plausibility {
    previous: Option<(RawFrame, u32)>,
    identical: u8,
    /// Odd fast currents since the RMS current last proved itself, and the
    /// newest of them, both on the scale of the fast register.
    fast_frames: u8,
    fast_current_ma: u32,
    /// How many frames in a row, up to the last, showed one.
    fast_in_a_row: u8,
    count_uj: u64,
    /// Counter steps accepted since the start.
    counts: u32,
}

impl Plausibility {
    pub const fn new(calibration: Calibration) -> Self {
        Self {
            previous: None,
            identical: 0,
            fast_frames: 0,
            fast_current_ma: 0,
            fast_in_a_row: 0,
            // One kWh is 3.6e12 microjoules (mW * ms).
            count_uj: 3_600_000_000_000 / calibration.energy_counts_per_kwh as u64,
            counts: 0,
        }
    }

    /// Steps of the chip's energy counter since the start, without resets and
    /// impossible jumps. Wraps.
    pub const fn counts(&self) -> u32 {
        self.counts
    }

    /// Time from the last request to the next.
    pub const fn request_interval_ms(&self) -> u32 {
        match self.fast_in_a_row {
            1 => FOLLOW_UP_MS,
            in_a_row @ 2..FAST_FRAMES => REQUEST_INTERVAL_MS - (in_a_row as u32 - 1) * SHIFT_MS,
            _ => REQUEST_INTERVAL_MS,
        }
    }

    pub fn check(&mut self, now_ms: u32, frame: RawFrame, measurement: Measurement) -> Verdict {
        // History first, so a contradictory frame still counts towards it.
        if let Some((previous, at_ms)) = self.previous.replace((frame, now_ms)) {
            self.identical = if previous == frame {
                self.identical.saturating_add(1)
            } else {
                0
            };
            self.count_energy(previous, frame, now_ms.wrapping_sub(at_ms));
        }
        let fast_differs = fast_current_differs(measurement);
        if fast_differs {
            self.fast_in_a_row = self.fast_in_a_row.saturating_add(1);
            self.fast_frames = self.fast_frames.saturating_add(1);
            self.fast_current_ma = measurement.fast_current_ma;
        } else {
            self.fast_in_a_row = 0;
            // Proven, or reported as broken and the load is gone.
            if self.fast_frames >= FAST_FRAMES || self.current_proves_itself(measurement) {
                self.fast_frames = 0;
            }
        }

        if fast_differs && self.fast_frames >= FAST_FRAMES {
            Verdict::Broken(Implausible::FastCurrent)
        } else if self.identical >= FROZEN_FRAMES - 1 {
            Verdict::Broken(Implausible::Frozen)
        } else if let Some(reason) = contradiction(frame, measurement) {
            Verdict::Contradiction(reason)
        } else if fast_differs || self.identical >= SUSPECT_FRAMES - 1 {
            Verdict::Suspect
        } else {
            Verdict::Sound
        }
    }

    /// The RMS current shows a load like the one that looked odd.
    fn current_proves_itself(&self, measurement: Measurement) -> bool {
        u64::from(measurement.current_ma) * FAST_PER_MILLE * u64::from(PROOF_DIVISOR)
            >= u64::from(self.fast_current_ma) * 1_000
    }

    fn count_energy(&mut self, previous: RawFrame, frame: RawFrame, elapsed_ms: u32) {
        let steps =
            frame.energy_counter.wrapping_sub(previous.energy_counter) & (COUNTER_MODULUS - 1);
        if u64::from(steps) * self.count_uj
            <= POSSIBLE_MW * u64::from(elapsed_ms) + 2 * self.count_uj
        {
            self.counts = self.counts.wrapping_add(steps);
        }
    }
}

/// What a frame says that no working meter can measure.
fn contradiction(frame: RawFrame, measurement: Measurement) -> Option<Implausible> {
    if !PERIOD_RANGE.contains(&frame.frequency_period) {
        return Some(Implausible::Frequency);
    }
    let power_mw = measurement.active_power_mw.unsigned_abs();
    if power_mw <= POWER_FLOOR_MW {
        return None;
    }
    if frame.status & STATUS_NO_LOAD != 0 {
        return Some(Implausible::PowerWithoutLoad);
    }
    // P * 1000 * 100 <= (V * I) * percent, both in units of 1e-8 W.
    let apparent = u64::from(measurement.voltage_mv) * u64::from(measurement.current_ma);
    (u64::from(power_mw - POWER_FLOOR_MW) * 100_000
        > apparent.saturating_mul(APPARENT_TOLERANCE_PERCENT))
    .then_some(Implausible::PowerAboveApparent)
}

/// The opposite, a fast current below the RMS current, is normal: a half-wave
/// or cycle-controlled load draws nothing in some cycles.
fn fast_current_differs(measurement: Measurement) -> bool {
    u64::from(measurement.fast_current_ma) * 1_000
        > (u64::from(measurement.current_ma) * FAST_FACTOR + FAST_OFFSET_MA) * FAST_PER_MILLE
}

/// Loads over time are in `plug-controller/tests/metering.rs`, on a model of
/// the chip that shares nothing with this code.
#[cfg(test)]
mod tests {
    use super::*;

    const CALIBRATION: Calibration = Calibration::common_reference_board();

    struct Meter {
        check: Plausibility,
        now_ms: u32,
    }

    impl Meter {
        fn new() -> Self {
            Self {
                check: Plausibility::new(CALIBRATION),
                now_ms: 0,
            }
        }

        fn check(&mut self, elapsed_ms: u32, frame: RawFrame) -> Verdict {
            self.now_ms = self.now_ms.wrapping_add(elapsed_ms);
            self.check.check(
                self.now_ms,
                frame,
                Measurement::from_raw(frame, CALIBRATION),
            )
        }
    }

    /// 1 A and 230 W; `index` moves the voltage by its last bits.
    fn frame(index: u32) -> RawFrame {
        RawFrame {
            current_rms: 251_066,
            voltage_rms: 15_883 * 230 + index,
            current_fast_rms: 251_066 * 363 / 1_000,
            active_power: 623 * 230,
            energy_counter: 0,
            frequency_period: 20_000,
            status: 0,
        }
    }

    #[test]
    fn energy_follows_a_wrap_and_ignores_resets_and_jumps() {
        let mut meter = Meter::new();
        let mut at = |counter: u32, elapsed_ms: u32| {
            meter.check(
                elapsed_ms,
                RawFrame {
                    energy_counter: counter,
                    ..frame(0)
                },
            );
            meter.check.counts()
        };
        assert_eq!(at(0xFF_FFFE, 1_000), 0);
        assert_eq!(at(0x00_0001, 1_000), 3);
        // A reset near the end of the range is not 196 kWh.
        assert_eq!(at(0xF0_0000, 1_000), 3);
        assert_eq!(at(0, 1_000), 3);
        assert_eq!(at(1, 1_000), 4);
        // Energy used while frames were lost still counts.
        assert_eq!(at(101, 60_000), 104);
    }

    #[test]
    fn contradictory_frames_are_rejected() {
        let mut meter = Meter::new();
        let mut index = 0;
        let mut check = |change: fn(&mut RawFrame)| {
            index += 1;
            let mut frame = frame(index);
            change(&mut frame);
            meter.check(1_000, frame)
        };
        for (change, reason) in [
            (
                (|frame| {
                    frame.current_rms = 0;
                    frame.active_power = 623 * 1_000;
                }) as fn(&mut RawFrame),
                Implausible::PowerAboveApparent,
            ),
            (
                |frame| frame.status = STATUS_NO_LOAD,
                Implausible::PowerWithoutLoad,
            ),
            (|frame| frame.frequency_period = 0, Implausible::Frequency),
            (
                |frame| frame.frequency_period = 15_000,
                Implausible::Frequency,
            ),
            (
                |frame| frame.frequency_period = 25_000,
                Implausible::Frequency,
            ),
        ] {
            assert_eq!(check(change), Verdict::Contradiction(reason));
        }
        assert_eq!(check(|_| {}), Verdict::Sound);
    }

    #[test]
    fn the_third_identical_frame_is_suspect_and_the_eighth_broken() {
        let mut meter = Meter::new();
        for _ in 1..SUSPECT_FRAMES {
            assert_eq!(meter.check(1_000, frame(0)), Verdict::Sound);
        }
        for _ in SUSPECT_FRAMES..FROZEN_FRAMES {
            assert_eq!(meter.check(1_000, frame(0)), Verdict::Suspect);
        }
        for _ in 0..3 {
            assert_eq!(
                meter.check(1_000, frame(0)),
                Verdict::Broken(Implausible::Frozen)
            );
        }
        assert_eq!(meter.check(1_000, frame(1)), Verdict::Sound);
    }

    #[test]
    fn only_a_measured_current_clears_a_suspicion() {
        let fast = |index| RawFrame {
            current_fast_rms: 20 * 91_137,
            ..frame(index)
        };
        let quiet = |index| RawFrame {
            current_rms: 0,
            current_fast_rms: 0,
            active_power: 0,
            ..frame(index)
        };
        let loaded = |index| RawFrame {
            current_rms: 3 * 251_066,
            ..frame(index)
        };
        let broken = Verdict::Broken(Implausible::FastCurrent);

        let mut meter = Meter::new();
        for index in 0..FAST_FRAMES as u32 - 1 {
            assert_eq!(meter.check(1_000, fast(3 * index)), Verdict::Suspect);
            assert_eq!(meter.check.request_interval_ms(), FOLLOW_UP_MS);
            assert_eq!(meter.check(400, quiet(3 * index + 1)), Verdict::Sound);
            assert_eq!(meter.check.request_interval_ms(), REQUEST_INTERVAL_MS);
            // 1 A is too little to explain 20 A.
            assert_eq!(meter.check(1_000, frame(3 * index + 2)), Verdict::Sound);
        }
        assert_eq!(meter.check(1_000, fast(100)), broken);
        assert_eq!(meter.check(400, fast(101)), broken);
        // The relay is open. The count starts again.
        assert_eq!(meter.check(400, quiet(102)), Verdict::Sound);
        assert_eq!(meter.check(1_000, fast(103)), Verdict::Suspect);

        let mut meter = Meter::new();
        for (index, interval_ms) in [(1, 400), (2, 870), (3, 740), (4, 610)] {
            assert_eq!(meter.check(1_000, fast(index)), Verdict::Suspect);
            assert_eq!(meter.check.request_interval_ms(), interval_ms);
        }
        assert_eq!(meter.check(1_000, fast(5)), broken);

        let mut meter = Meter::new();
        for index in 0..100 {
            assert_eq!(meter.check(1_000, fast(2 * index)), Verdict::Suspect);
            assert_eq!(meter.check(400, loaded(2 * index + 1)), Verdict::Sound);
        }
    }
}
