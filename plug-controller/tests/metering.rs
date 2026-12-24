//! Real loads and broken meters, from the waveform to the relay.
//!
//! [`Chip`] integrates mains current and voltage in half-millisecond steps and
//! fills its registers as the BL0942 datasheet describes. It shares no formula
//! with the checks it tests. The link, the control service and the interrupt's
//! order of work are the real ones.

mod common;

use std::collections::VecDeque;
use std::f64::consts::{PI, SQRT_2};

use bl0942::{Calibration, Link, LinkEvent, Port, PortError};
use common::{Flash, Nor};
use zigbee_plug_controller::{ControlService, FlashWork, Search};
use zigbee_plug_core::{Fault, ProtectionConfig, Reading, StartupCause};

const VOLTS: f64 = 230.0;
const STEP_MS: f64 = 0.5;
const STEPS_PER_CYCLE: u32 = 40;

/// Current in ampere at a time in ms; the voltage is `sin(2 pi 50 t)`.
type Load = Box<dyn Fn(f64) -> f64>;

#[derive(Clone, Copy, PartialEq)]
enum Defect {
    None,
    /// RMS current and power read zero; the fast current and the counter live.
    DeadCurrent,
    /// RMS current and power read a quarter.
    LowCurrent,
    /// The fast current reads 20 A without a load.
    StuckFastCurrent,
    /// No register changes any more.
    Frozen,
}

#[derive(Clone, Copy, Default)]
struct Registers {
    volts: f64,
    amps: f64,
    watts: f64,
    fast_amps: f64,
    joules: f64,
}

struct Chip {
    load: Load,
    relay_on: bool,
    defect: Defect,
    step: u32,
    /// The RMS and power registers cover 400 ms of the chip's own clock.
    steps_per_window: u32,
    /// Where these windows lie, relative to the requests.
    window_phase: u32,
    squares: (f64, f64),
    products: f64,
    rectified: f64,
    registers: Registers,
    answers: u32,
    frozen: Option<[u8; 23]>,
    rx: VecDeque<u8>,
    /// Requested, and answered after the chip's delay and the transfer.
    answer_in_ms: Option<u32>,
}

impl Chip {
    fn new(load: Load) -> Self {
        Self {
            load,
            relay_on: false,
            defect: Defect::None,
            step: 0,
            steps_per_window: 800,
            window_phase: 0,
            squares: (0.0, 0.0),
            products: 0.0,
            rectified: 0.0,
            registers: Registers {
                volts: VOLTS,
                ..Registers::default()
            },
            answers: 0,
            frozen: None,
            rx: VecDeque::new(),
            answer_in_ms: None,
        }
    }

    fn run_10_ms(&mut self) {
        for _ in 0..20 {
            // The middle of the step.
            let t_ms = (f64::from(self.step) + 0.5) * STEP_MS;
            let volts = VOLTS * SQRT_2 * (2.0 * PI * 0.05 * t_ms).sin();
            let amps = if self.relay_on {
                (self.load)(t_ms)
            } else {
                0.0
            };
            self.squares.0 += volts * volts;
            self.squares.1 += amps * amps;
            self.products += volts * amps;
            self.rectified += amps.abs();
            self.registers.joules += volts * amps * STEP_MS / 1_000.0;
            self.step += 1;
            if self.step.is_multiple_of(STEPS_PER_CYCLE) {
                // The rectified mean, scaled to read true for a sine.
                self.registers.fast_amps =
                    self.rectified / f64::from(STEPS_PER_CYCLE) * PI / (2.0 * SQRT_2);
                self.rectified = 0.0;
            }
            if (self.step + self.window_phase).is_multiple_of(self.steps_per_window) {
                let steps = f64::from(self.steps_per_window);
                self.registers.volts = (self.squares.0 / steps).sqrt();
                self.registers.amps = (self.squares.1 / steps).sqrt();
                self.registers.watts = self.products / steps;
                self.squares = (0.0, 0.0);
                self.products = 0.0;
            }
        }
        self.answer_in_ms = match self.answer_in_ms {
            Some(left_ms) if left_ms > 10 => Some(left_ms - 10),
            Some(_) => {
                let frame = self.frame();
                self.rx.extend(frame);
                None
            }
            None => None,
        };
    }

    fn frame(&mut self) -> [u8; 23] {
        if let Some(frame) = self.frozen {
            return frame;
        }
        self.answers += 1;
        let mut shown = self.registers;
        match self.defect {
            Defect::DeadCurrent => (shown.amps, shown.watts) = (0.0, 0.0),
            Defect::LowCurrent => (shown.amps, shown.watts) = (shown.amps / 4.0, shown.watts / 4.0),
            Defect::StuckFastCurrent => shown.fast_amps = 20.0,
            Defect::None | Defect::Frozen => {}
        }
        // The chip suppresses small loads and says so.
        let no_load = shown.watts < 2.0;
        let mut frame = [0u8; 23];
        frame[0] = 0x55;
        let mut put = |at: usize, value: f64| {
            frame[at..at + 3].copy_from_slice(&(value as u32).to_le_bytes()[..3]);
        };
        put(1, shown.amps * 251_066.0);
        // Noise of 0.03 % on the voltage.
        put(
            4,
            shown.volts * 15_883.0 + f64::from(self.answers * 7_919 % 1_009),
        );
        put(7, shown.fast_amps * 251_066.0 * 0.363);
        put(10, if no_load { 0.0 } else { shown.watts * 623.0 });
        put(13, shown.joules * 5_347.0 / 3_600_000.0);
        frame[16..18].copy_from_slice(&20_000u16.to_le_bytes());
        frame[19] = if no_load { 0b10 } else { 0 };
        let sum = frame[..22]
            .iter()
            .fold(0x58u8, |sum, byte| sum.wrapping_add(*byte));
        frame[22] = !sum;
        if self.defect == Defect::Frozen {
            self.frozen = Some(frame);
        }
        frame
    }
}

impl Port for Chip {
    fn read(&mut self) -> Result<Option<u8>, PortError> {
        Ok(self.rx.pop_front())
    }

    fn write_request(&mut self, _: [u8; 2]) -> Result<(), PortError> {
        self.answer_in_ms = Some(60);
        Ok(())
    }

    fn reset(&mut self) {
        self.rx.clear();
    }
}

struct Bench {
    chip: Chip,
    link: Link,
    service: ControlService<Flash>,
    now_ms: u32,
}

impl Bench {
    fn new(load: Load) -> Self {
        Self {
            chip: Chip::new(load),
            link: Link::new(0, Calibration::common_reference_board(), 0).unwrap(),
            service: ControlService::start(
                ProtectionConfig::DEFAULT,
                Flash::new(Nor::new()),
                StartupCause::PowerOn,
                0,
            )
            .unwrap(),
            now_ms: 0,
        }
    }

    /// The relay has just closed on `load`.
    fn on(load: Load) -> Self {
        let mut bench = Self::new(load);
        bench.switch_on();
        while !bench.chip.relay_on {
            bench.run(10);
            assert!(bench.now_ms < 5_000, "the relay must close");
        }
        bench
    }

    fn switch_on(&mut self) {
        let _ = self.service.exchange_relay(self.now_ms, Some(true));
    }

    /// The platform's interrupt.
    fn run(&mut self, duration_ms: u32) {
        for _ in 0..duration_ms / 10 {
            self.now_ms += 10;
            self.chip.run_10_ms();
            let guard = self.service.guard_mut();
            match self.link.poll(self.now_ms, &mut self.chip) {
                LinkEvent::Idle => {}
                LinkEvent::Reading(reading) => guard.on_reading(
                    self.now_ms,
                    Reading {
                        voltage_mv: reading.measurement.voltage_mv,
                        current_ma: reading.measurement.current_ma,
                        active_power_mw: reading.measurement.active_power_mw,
                        suspect: reading.suspect,
                    },
                ),
                LinkEvent::Implausible(_) => guard.on_implausible(false),
                LinkEvent::Broken(_) => guard.on_implausible(true),
                LinkEvent::Lost => guard.on_lost(),
            }
            self.service.note_meter(self.link.is_waiting());
            self.chip.relay_on = self.service.tick(self.now_ms, false).relay_on;
            self.service.secure(self.now_ms);
        }
    }

    /// Time until the relay opens, within `limit_ms`.
    fn opens_within(&mut self, limit_ms: u32) -> Option<(u32, Option<Fault>)> {
        let start_ms = self.now_ms;
        while self.now_ms - start_ms < limit_ms {
            self.run(10);
            if !self.chip.relay_on {
                return Some((self.now_ms - start_ms, self.service.guard().fault()));
            }
        }
        None
    }
}

fn sine(t_ms: f64) -> f64 {
    SQRT_2 * (2.0 * PI * 0.05 * t_ms).sin()
}

/// A resistive load of `amps`, on for `on_ms` in every `period_ms`.
fn pulsed(amps: f64, period_ms: f64, on_ms: f64, phase_ms: f64) -> Load {
    Box::new(move |t_ms| {
        if (t_ms + phase_ms).rem_euclid(period_ms) < on_ms {
            amps * sine(t_ms)
        } else {
            0.0
        }
    })
}

/// Every phase between the load's rhythm and the requests, `step_ms` apart.
fn stays_on(name: &str, seconds: u32, period_ms: u32, step_ms: usize, load: impl Fn(f64) -> Load) {
    for phase_ms in (0..period_ms).step_by(step_ms) {
        let opened = Bench::on(load(f64::from(phase_ms))).opens_within(seconds * 1_000);
        assert_eq!(opened, None, "{name}, phase {phase_ms} ms");
    }
}

/// 2 kW for 0.4 s in every 2 s: the power registers can read zero in every
/// frame while the energy counter runs.
#[test]
fn a_burst_controlled_heater_stays_on() {
    stays_on("0.4 s in 2 s", 150, 2_000, 50, |phase_ms| {
        pulsed(8.7, 2_000.0, 400.0, phase_ms)
    });
}

/// In step with the 1 s requests, and with the intervals that follow a suspect
/// frame: every frame could show a current that has just begun.
#[test]
fn a_heater_in_step_with_the_requests_stays_on() {
    for period_ms in [130, 200, 250, 400, 480, 500, 610, 740, 870, 1_000] {
        for on_ms in [20, 60, 100, 200, 400] {
            if on_ms < period_ms {
                stays_on(
                    &format!("{on_ms} ms in {period_ms} ms"),
                    15,
                    period_ms,
                    20,
                    |phase_ms| pulsed(15.0, f64::from(period_ms), f64::from(on_ms), phase_ms),
                );
            }
        }
    }
    // A rhythm that drifts slowly through every phase.
    stays_on("drifting", 2_600, 1, 1, |_| {
        pulsed(8.7, 1_000.4, 200.0, 0.0)
    });
}

/// One mains cycle of 15 A every two seconds or so. Whether the RMS window that
/// contains it has ended when the frame is read depends on both phases.
#[test]
fn single_cycles_far_apart_stay_on_at_every_window_phase() {
    // Two that once tripped, after 60 s and 13 s.
    for (period_ms, phase_ms, steps_per_window, window_phase) in
        [(1_900.0, 1_160.0, 760, 0), (2_400.0, 1_760.0, 800, 280)]
    {
        let mut bench = Bench::new(pulsed(15.0, period_ms, 20.0, phase_ms));
        bench.chip.steps_per_window = steps_per_window;
        bench.chip.window_phase = window_phase;
        bench.switch_on();
        bench.run(4_000);
        assert_eq!(bench.opens_within(90_000), None, "{period_ms}");
    }
    for period_ms in [1_900, 2_400] {
        for phase_ms in (0..period_ms).step_by(50) {
            for window_phase in (0..800).step_by(100) {
                let load = pulsed(15.0, f64::from(period_ms), 20.0, f64::from(phase_ms));
                let mut bench = Bench::new(load);
                bench.chip.window_phase = window_phase;
                bench.switch_on();
                bench.run(4_000);
                assert!(bench.chip.relay_on);
                let opened = bench.opens_within(30_000);
                assert_eq!(opened, None, "{period_ms} {phase_ms} {window_phase}");
            }
        }
    }
}

#[test]
fn a_thermostat_stays_on() {
    for (period_ms, on_ms) in [(7_000, 3_000), (40_000, 7_000)] {
        stays_on("thermostat", 200, period_ms, 1_000, |phase_ms| {
            pulsed(8.7, f64::from(period_ms), f64::from(on_ms), phase_ms)
        });
    }
}

/// Eight times its 2 A at the start, decaying within a second, and a power
/// factor of 0.6. It runs for 8 s in every 20 s.
#[test]
fn a_motor_that_starts_again_and_again_stays_on() {
    stays_on("motor", 100, 1_000, 50, |phase_ms| {
        Box::new(move |t_ms| {
            let running_ms = (t_ms + phase_ms).rem_euclid(20_000.0);
            if running_ms < 8_000.0 {
                let amps = 2.0 * (1.0 + 7.0 * (-running_ms / 200.0).exp());
                amps * SQRT_2 * (2.0 * PI * 0.05 * t_ms - 0.93).sin()
            } else {
                0.0
            }
        })
    });
}

/// A dimmer conducts at the end of each half cycle, a hair dryer at half power
/// in one of two half cycles.
#[test]
fn dimmed_and_half_wave_loads_stay_on() {
    for conducting in [0.05, 0.2, 0.5, 0.8] {
        stays_on("dimmer", 60, 1, 1, |_| {
            Box::new(move |t_ms| {
                if t_ms.rem_euclid(10.0) >= 10.0 * (1.0 - conducting) {
                    13.0 * sine(t_ms)
                } else {
                    0.0
                }
            })
        });
    }
    stays_on("half wave", 60, 1, 1, |_| {
        Box::new(|t_ms| 8.0 * sine(t_ms).max(0.0))
    });
}

/// The network stack needs an erase while such a load runs. Odd readings are
/// part of it, but a moment comes long before the relay would open for it.
#[test]
fn an_erase_finds_its_moment_under_every_healthy_load() {
    let mut longest_ms = 0;
    let mut check = |name: &str, load: Load| {
        let mut bench = Bench::on(load);
        bench.run(12_000);
        for _ in 0..4 {
            let start_ms = bench.now_ms;
            let mut search = Search::new();
            while !bench
                .service
                .allows(bench.now_ms, FlashWork::EraseNow, &mut search)
            {
                bench.run(10);
                assert!(bench.chip.relay_on, "{name}");
            }
            longest_ms = longest_ms.max(bench.now_ms - start_ms);
            // The erase: the load goes on, the interrupt does not.
            for _ in 0..80 {
                bench.chip.run_10_ms();
            }
            bench.now_ms += 800;
            assert_eq!(bench.opens_within(3_170), None, "{name}");
        }
    };
    check("12 A", Box::new(|t_ms| 12.0 * sine(t_ms)));
    check("15.8 A", Box::new(|t_ms| 15.8 * sine(t_ms)));
    check("half wave", Box::new(|t_ms| 20.0 * sine(t_ms).max(0.0)));
    for (period_ms, on_ms) in [
        (130, 60),
        (250, 200),
        (500, 400),
        (1_000, 100),
        (1_000, 400),
        (1_000, 800),
        (2_000, 400),
        (2_000, 1_600),
        (3_200, 2_400),
        (7_000, 3_000),
        (40_000, 33_000),
    ] {
        for phase_ms in (0..period_ms).step_by(period_ms as usize / 10) {
            check(
                &format!("{on_ms} ms in {period_ms} ms, phase {phase_ms} ms"),
                pulsed(
                    15.0,
                    f64::from(period_ms),
                    f64::from(on_ms),
                    f64::from(phase_ms),
                ),
            );
        }
    }
    assert!(longest_ms < 22_000, "{longest_ms}");
}

/// RMS current and power read zero while the load draws 20 A. The relay opens
/// with the fifth such frame, whenever the channel dies.
#[test]
fn a_dead_current_channel_opens_the_relay_with_the_fifth_frame() {
    for dies_after_ms in (5_000..6_000).step_by(50) {
        let mut bench = Bench::on(Box::new(|t_ms| 14.0 * sine(t_ms)));
        bench.run(dies_after_ms);
        bench.chip.defect = Defect::DeadCurrent;
        bench.chip.load = Box::new(|t_ms| 20.0 * sine(t_ms));
        let (after_ms, fault) = bench.opens_within(10_000).unwrap();
        assert_eq!(fault, Some(Fault::MeterImplausible));
        assert!(after_ms <= 3_800, "{after_ms} ms");
    }
}

#[test]
fn a_current_channel_that_reads_too_low_is_found_at_a_steady_load() {
    let mut bench = Bench::on(Box::new(|t_ms| 14.0 * sine(t_ms)));
    bench.run(5_000);
    bench.chip.defect = Defect::LowCurrent;
    let (after_ms, fault) = bench.opens_within(10_000).unwrap();
    assert_eq!(fault, Some(Fault::MeterImplausible));
    assert!(after_ms <= 4_000, "{after_ms} ms");
}

/// The current channel fails behind a load that a thermostat switches. A frame
/// without load says nothing about the channel, so it must not clear it.
#[test]
fn a_dead_current_channel_is_found_behind_a_switching_load() {
    // Not whole seconds: in exact step with the requests, a load can stay unseen
    // until it drifts.
    for (period_ms, on_ms, limit_ms) in [
        (3_700, 3_200, 6_000),
        (5_030, 1_000, 20_000),
        (60_030, 4_000, 60_000),
        (2_030, 400, 150_000),
    ] {
        for phase_ms in (0..period_ms).step_by(period_ms as usize / 20) {
            let load = |amps| {
                pulsed(
                    amps,
                    f64::from(period_ms),
                    f64::from(on_ms),
                    f64::from(phase_ms),
                )
            };
            let mut bench = Bench::on(load(10.0));
            bench.run(5_000);
            bench.chip.defect = Defect::DeadCurrent;
            bench.chip.load = load(20.0);
            let opened = bench.opens_within(limit_ms);
            assert!(
                matches!(opened, Some((_, Some(Fault::MeterImplausible)))),
                "{on_ms} ms in {period_ms} ms, phase {phase_ms} ms"
            );
        }
    }
}

/// Short inrushes far apart, for a day of them, with a chip clock that is off
/// by up to 5 %. Suspicion must not pile up on a healthy meter.
#[test]
fn single_inrushes_never_add_up() {
    for steps_per_window in [760, 800, 840] {
        for inrush_ms in [20.0, 60.0, 150.0, 300.0] {
            let mut bench = Bench::on(Box::new(move |t_ms| {
                let since_ms = t_ms.rem_euclid(3_137.0);
                let amps = if since_ms < inrush_ms { 40.0 } else { 0.4 };
                amps * sine(t_ms)
            }));
            bench.chip.steps_per_window = steps_per_window;
            let opened = bench.opens_within(1_500_000);
            assert_eq!(opened, None, "{inrush_ms} ms, {steps_per_window}");
        }
    }
}

/// The button clears the fault, not the defect. It is found again.
#[test]
fn a_dead_current_channel_trips_again_after_the_fault_was_cleared() {
    let mut bench = Bench::on(Box::new(|t_ms| 14.0 * sine(t_ms)));
    bench.chip.defect = Defect::DeadCurrent;
    for _ in 0..3 {
        assert!(bench.opens_within(4_000).is_some());
        bench.run(3_000);
        bench.service.guard_mut().acknowledge();
        // The attribute first learns that the relay opened.
        let _ = bench.service.exchange_relay(bench.now_ms, None);
        bench.switch_on();
        while !bench.chip.relay_on {
            bench.run(10);
            assert!(bench.service.guard().wants_on(), "unloaded, it looks fine");
        }
    }
}

#[test]
fn frozen_registers_open_the_relay_with_the_eighth_frame() {
    let mut bench = Bench::on(Box::new(|t_ms| 5.0 * sine(t_ms)));
    bench.run(5_000);
    bench.chip.defect = Defect::Frozen;
    let (after_ms, fault) = bench.opens_within(20_000).unwrap();
    assert_eq!(fault, Some(Fault::MeterImplausible));
    assert!(after_ms <= 8_100, "{after_ms} ms");
}

/// The first frames of a broken meter look possible one by one. They must not
/// add up to three good readings.
#[test]
fn a_meter_that_is_broken_from_the_start_never_closes_the_relay() {
    for defect in [Defect::StuckFastCurrent, Defect::Frozen] {
        let mut bench = Bench::new(Box::new(sine));
        bench.chip.defect = defect;
        for _ in 0..200 {
            if !bench.service.guard().wants_on() {
                bench.switch_on();
            }
            bench.run(100);
            assert!(!bench.chip.relay_on);
        }
    }
}

/// The model itself: a steady load reads what it is.
#[test]
fn the_chip_model_measures_a_steady_load() {
    let mut bench = Bench::on(Box::new(|t_ms| 10.0 * sine(t_ms)));
    bench.run(5_000);
    let Registers {
        volts,
        amps,
        watts,
        fast_amps,
        ..
    } = bench.chip.registers;
    for (value, expected) in [
        (volts, 230.0),
        (amps, 10.0),
        (watts, 2_300.0),
        (fast_amps, 10.0),
    ] {
        assert!((value / expected - 1.0).abs() < 0.01, "{value} {expected}");
    }
}
