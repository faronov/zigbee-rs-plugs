//! Is a checksum-valid frame a live, self-consistent measurement?
//!
//! The checksum only proves the transfer. A chip whose registers are stuck, or
//! that lost one measuring channel, still sends valid frames, and protection
//! limits never trigger on them. The chip measures the load in three ways:
//! RMS current and power, a separate fast current, and an energy counter.
//! These checks compare them, and look for what cannot be true on a working
//! meter:
//!
//! - real power above the apparent power `V * I`;
//! - power reported while the chip flags "no load";
//! - no mains frequency, although the plug is powered from the mains;
//! - a fast current far above the RMS current, several frames in a row;
//! - an energy counter and measured power that differ by more than a factor of
//!   three over the time it takes to use [`WINDOW_COUNTS`];
//! - a frame identical to the previous ones in every register. The voltage
//!   register resolves 63 uV, so it moves on a live supply even at zero load.
//!
//! A steady load, no load at all, a low power factor, and a load that switches
//! are valid for any length of time.

use crate::{COUNTER_MODULUS, Calibration, Measurement, RawFrame};

/// Accepted mains period in the chip's microsecond units: 45 to 65 Hz.
const PERIOD_RANGE: core::ops::RangeInclusive<u16> = 15_384..=22_222;
/// Tolerance on `V * I`: gain errors of three channels, and the current
/// register's noise near zero.
const APPARENT_TOLERANCE_PERCENT: u64 = 125;
const POWER_FLOOR_MW: u32 = 10_000;
/// Consecutive identical frames that mean the registers are frozen.
pub const FROZEN_FRAMES: u8 = 8;
/// Status bit: the chip sees no load and forces power and current to zero.
const STATUS_NO_LOAD: u8 = 1 << 1;

/// `I_FAST_RMS` is 0.363 times `I_RMS` for the same current (BL0942 datasheet,
/// fast RMS section).
const FAST_PER_MILLE: u64 = 363;
/// The fast current covers one mains cycle, the RMS current 400 ms. It may be
/// this many times higher, plus the offset, before a frame counts.
const FAST_FACTOR: u64 = 2;
const FAST_OFFSET_MA: u64 = 2_000;
/// Such frames in a row. An inrush or a cycle-controlled heater does not
/// produce them.
pub const FAST_FRAMES: u8 = 5;

/// Energy after which counter and power are compared, in counter steps
/// (0.19 Wh each on the reference board). That takes 8 s at 3.4 kW.
pub const WINDOW_COUNTS: u64 = 40;
/// Accepted ratio. A switching load can fool the power samples by its rhythm,
/// but not by this much for a whole window.
const ENERGY_FACTOR: u64 = 3;
/// Frames further apart are not compared: nobody knows what the load did.
const CONTIGUOUS_MS: u32 = 2_500;
/// Frames without load after which the comparison starts fresh.
const IDLE_FRAMES: u8 = 10;
/// No load behind a household socket uses more. A counter that moved faster
/// was reset or misread.
const POSSIBLE_MW: u64 = 20_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Implausible {
    PowerAboveApparent,
    PowerWithoutLoad,
    Frequency,
    FastCurrent,
    Energy,
    Frozen,
}

/// Checks consecutive frames of one meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plausibility {
    previous: Option<Previous>,
    identical: u8,
    fast_frames: u8,
    idle_frames: u8,
    energy_differs: bool,
    /// Energy of the current window in microjoules (mW * ms).
    counted_uj: u64,
    measured_uj: u64,
    count_uj: u64,
    /// Counter steps accepted since the start.
    counts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Previous {
    frame: RawFrame,
    power_mw: u32,
    at_ms: u32,
}

impl Plausibility {
    pub const fn new(calibration: Calibration) -> Self {
        Self {
            previous: None,
            identical: 0,
            fast_frames: 0,
            idle_frames: 0,
            energy_differs: false,
            counted_uj: 0,
            measured_uj: 0,
            // One kWh is 3.6e12 microjoules.
            count_uj: 3_600_000_000_000 / calibration.energy_counts_per_kwh as u64,
            counts: 0,
        }
    }

    /// Steps of the chip's energy counter since the start, without resets and
    /// impossible jumps. Wraps.
    pub const fn counts(&self) -> u32 {
        self.counts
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
            self.compare_energy(previous, frame, power_mw, now_ms);
        }
        self.fast_frames = if fast_current_differs(measurement) {
            self.fast_frames.saturating_add(1)
        } else {
            0
        };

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
        if self.fast_frames >= FAST_FRAMES {
            return Err(Implausible::FastCurrent);
        }
        if self.energy_differs {
            return Err(Implausible::Energy);
        }
        if self.identical >= FROZEN_FRAMES - 1 {
            return Err(Implausible::Frozen);
        }
        Ok(())
    }

    fn compare_energy(&mut self, previous: Previous, frame: RawFrame, power_mw: u32, now_ms: u32) {
        let elapsed_ms = now_ms.wrapping_sub(previous.at_ms);
        let steps = frame
            .energy_counter
            .wrapping_sub(previous.frame.energy_counter)
            & (COUNTER_MODULUS - 1);
        let counted_uj = u64::from(steps) * self.count_uj;
        if counted_uj > POSSIBLE_MW * u64::from(elapsed_ms) + 2 * self.count_uj {
            return;
        }
        self.counts = self.counts.wrapping_add(steps);

        self.idle_frames = if steps == 0 && power_mw <= POWER_FLOOR_MW {
            self.idle_frames.saturating_add(1)
        } else {
            0
        };
        if self.idle_frames >= IDLE_FRAMES {
            self.start_window();
            self.energy_differs = false;
            return;
        }
        if elapsed_ms > CONTIGUOUS_MS {
            return;
        }
        self.counted_uj += counted_uj;
        self.measured_uj +=
            (u64::from(power_mw) + u64::from(previous.power_mw)) / 2 * u64::from(elapsed_ms);
        let (less, more) = if self.counted_uj < self.measured_uj {
            (self.counted_uj, self.measured_uj)
        } else {
            (self.measured_uj, self.counted_uj)
        };
        if more >= WINDOW_COUNTS * self.count_uj {
            self.energy_differs = less * ENERGY_FACTOR < more;
            self.start_window();
        }
    }

    const fn start_window(&mut self) {
        self.counted_uj = 0;
        self.measured_uj = 0;
    }
}

/// The opposite, a fast current below the RMS current, is normal: a half-wave
/// or cycle-controlled load draws nothing in some cycles.
fn fast_current_differs(measurement: Measurement) -> bool {
    u64::from(measurement.fast_current_ma) * 1_000
        > (u64::from(measurement.current_ma) * FAST_FACTOR + FAST_OFFSET_MA) * FAST_PER_MILLE
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALIBRATION: Calibration = Calibration::common_reference_board();
    const AMPERE: u32 = 251_066;

    /// Frames of a working meter at 1 Hz: the voltage moves by a few LSB, and
    /// fast current and counter follow the load.
    struct Meter {
        check: Plausibility,
        now_ms: u32,
        frames: u32,
        energy_uj: u64,
        last_mw: u32,
    }

    impl Meter {
        fn new() -> Self {
            Self {
                check: Plausibility::new(CALIBRATION),
                now_ms: 0,
                frames: 0,
                energy_uj: 0,
                last_mw: 0,
            }
        }

        /// The frame one second later.
        fn frame(&mut self, current_ma: u32, watts: u32) -> RawFrame {
            self.frame_after(1_000, current_ma, watts)
        }

        fn frame_after(&mut self, elapsed_ms: u32, current_ma: u32, watts: u32) -> RawFrame {
            let power_mw = watts * 1_000;
            self.energy_uj += u64::from(power_mw + self.last_mw) / 2 * u64::from(elapsed_ms);
            self.last_mw = power_mw;
            self.now_ms = self.now_ms.wrapping_add(elapsed_ms);
            self.frames += 1;
            let rms = (u64::from(current_ma) * u64::from(AMPERE) / 1_000) as u32;
            RawFrame {
                current_rms: rms,
                voltage_rms: 15_883 * 230 + self.frames % 3,
                current_fast_rms: (u64::from(rms) * FAST_PER_MILLE / 1_000) as u32,
                active_power: (623 * watts) as i32,
                energy_counter: (self.energy_uj / self.check.count_uj) as u32
                    & (COUNTER_MODULUS - 1),
                frequency_period: 20_000,
                status: if watts == 0 { STATUS_NO_LOAD } else { 0 },
            }
        }

        fn check(&mut self, frame: RawFrame) -> Result<(), Implausible> {
            self.check.check(
                self.now_ms,
                frame,
                Measurement::from_raw(frame, CALIBRATION),
            )
        }

        fn step(&mut self, current_ma: u32, watts: u32) -> Result<(), Implausible> {
            let frame = self.frame(current_ma, watts);
            self.check(frame)
        }
    }

    /// First frame the check rejects, within `frames`.
    fn first_rejected(
        frames: u32,
        mut next: impl FnMut(&mut Meter) -> RawFrame,
    ) -> Option<(u32, Implausible)> {
        let mut meter = Meter::new();
        (0..frames).find_map(|index| {
            let frame = next(&mut meter);
            meter.check(frame).err().map(|reason| (index, reason))
        })
    }

    #[test]
    fn steady_loads_and_no_load_stay_valid() {
        for (current_ma, watts) in [
            (0, 0),
            (60, 5),
            (1_000, 230),
            (16_000, 3_680),
            // A motor at idle and a capacitor: low power factor.
            (5_000, 60),
            (3_000, 0),
        ] {
            let rejected = first_rejected(20_000, |meter| meter.frame(current_ma, watts));
            assert_eq!(rejected, None, "{current_ma} mA {watts} W");
        }
    }

    #[test]
    fn switching_loads_and_transients_stay_valid() {
        // A thermostat, a pump that starts, and a heater that runs one second
        // in five, always seen at its worst moment.
        let mut meter = Meter::new();
        for second in 0..20_000u32 {
            let on = second % 40 < 7;
            meter
                .step(if on { 8_000 } else { 0 }, if on { 1_840 } else { 0 })
                .unwrap();
        }
        for _ in 0..200 {
            let mut inrush = meter.frame(4_000, 700);
            inrush.current_fast_rms = 40 * AMPERE / 1_000 * 363;
            meter.check(inrush).unwrap();
            for _ in 0..5 {
                meter.step(4_000, 700).unwrap();
            }
        }
        // A half-wave load: the fast current is 1.41 times the RMS current in
        // one half cycle and zero in the other.
        for second in 0..2_000u32 {
            let mut half = meter.frame(5_000, 800);
            half.current_fast_rms = if second % 2 == 0 {
                (half.current_fast_rms as u64 * 1_414 / 1_000) as u32
            } else {
                0
            };
            meter.check(half).unwrap();
        }
    }

    /// The case that all single-frame checks pass: RMS current and power read
    /// zero while the load draws 20 A.
    #[test]
    fn dead_current_and_power_channels_are_noticed() {
        let dead = |meter: &mut Meter| {
            let live = meter.frame(20_000, 4_600);
            RawFrame {
                current_rms: 0,
                active_power: 0,
                status: STATUS_NO_LOAD,
                ..live
            }
        };
        let (index, reason) = first_rejected(60, dead).unwrap();
        assert_eq!((index, reason), (4, Implausible::FastCurrent));

        // Without the fast current, the counter alone gives it away.
        let (index, reason) = first_rejected(60, |meter| RawFrame {
            current_fast_rms: 0,
            ..dead(meter)
        })
        .unwrap();
        assert_eq!(reason, Implausible::Energy);
        assert!(index <= 10, "{index}");
    }

    #[test]
    fn a_stopped_energy_counter_is_noticed() {
        for (watts, within) in [(3_400, 10), (500, 60), (60, 460)] {
            let (index, reason) = first_rejected(1_000, |meter| RawFrame {
                energy_counter: 7,
                ..meter.frame(watts * 5, watts)
            })
            .unwrap();
            assert_eq!(reason, Implausible::Energy);
            assert!(index <= within, "{watts} W: {index}");
        }
    }

    /// Two readings of 600 W six seconds apart, with the load off in between
    /// and afterwards.
    #[test]
    fn lost_frames_are_not_held_against_a_switched_load() {
        let mut meter = Meter::new();
        let mut first = meter.frame(2_600, 600);
        first.energy_counter = 7;
        meter.check(first).unwrap();
        for (elapsed_ms, current_ma, watts) in [(6_000, 2_600, 600), (1_000, 0, 0), (1_000, 0, 0)] {
            let mut frame = meter.frame_after(elapsed_ms, current_ma, watts);
            frame.energy_counter = 7;
            assert_eq!(meter.check(frame), Ok(()));
        }
    }

    #[test]
    fn an_unloaded_meter_recovers_from_an_energy_difference() {
        let mut meter = Meter::new();
        while !meter.check.energy_differs {
            let mut frame = meter.frame(16_000, 3_600);
            frame.energy_counter = 7;
            let _ = meter.check(frame);
        }
        // The relay opened, so the counter never moves again.
        let mut results = [Ok(()); 12];
        for result in &mut results {
            let mut frame = meter.frame(0, 0);
            frame.energy_counter = 7;
            *result = meter.check(frame);
        }
        assert_eq!(results[0], Err(Implausible::Energy));
        assert_eq!(results[11], Ok(()));
    }

    #[test]
    fn energy_follows_a_wrap_and_ignores_resets_and_jumps() {
        let mut meter = Meter::new();
        let mut at = |counter: u32, elapsed_ms: u32| {
            let mut frame = meter.frame_after(elapsed_ms, 1_000, 230);
            frame.energy_counter = counter;
            let _ = meter.check(frame);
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
        let mut frame = meter.frame(1_000, 230);
        frame.current_rms = 0;
        frame.active_power = 623 * 1_000;
        assert_eq!(meter.check(frame), Err(Implausible::PowerAboveApparent));

        let mut frame = meter.frame(1_000, 230);
        frame.status = STATUS_NO_LOAD;
        assert_eq!(meter.check(frame), Err(Implausible::PowerWithoutLoad));

        for period in [0, 15_000, 25_000] {
            let mut frame = meter.frame(1_000, 230);
            frame.frequency_period = period;
            assert_eq!(meter.check(frame), Err(Implausible::Frequency));
        }
    }

    #[test]
    fn frozen_registers_are_noticed() {
        let mut meter = Meter::new();
        let frame = meter.frame(0, 0);
        for index in 0..20 {
            meter.now_ms += 1_000;
            let expected = if index < FROZEN_FRAMES - 1 {
                Ok(())
            } else {
                Err(Implausible::Frozen)
            };
            assert_eq!(meter.check(frame), expected, "{index}");
        }
    }
}
