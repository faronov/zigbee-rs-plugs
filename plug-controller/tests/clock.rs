//! The control interrupt on timers that behave like those of the TLSR8258.

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{Flash, Nor};
use zigbee_plug_controller::{ControlClock, ControlService, ControlTimers, NetworkStatus};
use zigbee_plug_core::{ProtectionConfig, StartupCause, TickMillis};

const TICKS_PER_MS: u32 = 24_000;
const PERIOD_MS: u32 = 10;
/// As in the TLSR8258 firmware.
const WATCHDOG_MS: u64 = 4_000;

/// Counts up. At the capture value it starts over at zero and notes that.
#[derive(Clone, Copy)]
struct Timer {
    ticks: u32,
    capture: u32,
    reached: bool,
}

impl Timer {
    const PARKED: Self = Self {
        ticks: 0,
        capture: u32::MAX,
        reached: false,
    };

    fn run(&mut self, ticks: u64) {
        let start = u64::from(self.ticks);
        let capture = u64::from(self.capture);
        let end = start + ticks;
        // One that is past its capture value goes through all bits first.
        let first = if start < capture {
            capture
        } else {
            (1 << 32) + capture
        };
        if end < first {
            self.ticks = end as u32;
        } else {
            self.ticks = ((end - first) % capture) as u32;
            self.reached = true;
        }
    }
}

/// The chip: both timers, the time since power-up and the watchdog.
#[derive(Clone)]
struct Chip(Rc<RefCell<[Timer; 2]>>, Rc<Cell<u64>>);

impl Chip {
    fn new(clock_ticks: u32) -> Self {
        let clock = Timer {
            ticks: clock_ticks,
            ..Timer::PARKED
        };
        Self(Rc::new(RefCell::new([clock, Timer::PARKED])), Rc::default())
    }

    fn run_us(&self, us: u32) {
        let ticks = u64::from(us) * u64::from(TICKS_PER_MS) / 1_000;
        for timer in self.0.borrow_mut().iter_mut() {
            timer.run(ticks);
        }
        self.1.set(self.1.get() + ticks);
    }

    fn real_ms(&self) -> u64 {
        self.1.get() / u64::from(TICKS_PER_MS)
    }
}

impl ControlTimers for Chip {
    const TICKS_PER_MS: u32 = TICKS_PER_MS;

    fn clock_ticks(&self) -> u32 {
        self.0.borrow()[0].ticks
    }

    fn start_period_timer(&mut self) {
        self.0.borrow_mut()[1] = Timer::PARKED;
    }

    fn set_period_capture(&mut self, ticks: u32) {
        self.0.borrow_mut()[1].capture = ticks;
    }

    fn take_period(&mut self) -> bool {
        core::mem::take(&mut self.0.borrow_mut()[1].reached)
    }
}

/// What a control interrupt needs from its clock.
trait Clock {
    fn on_period(&mut self);
    fn now_ms(&mut self) -> u32;
}

impl Clock for ControlClock<Chip> {
    fn on_period(&mut self) {}

    fn now_ms(&mut self) -> u32 {
        ControlClock::now_ms(self)
    }
}

/// How the plug did it before a real chip was tried: the period timer as the
/// clock, with a capture value that moves ahead.
struct OneTimerForBoth(Chip, TickMillis);

impl OneTimerForBoth {
    fn start(mut chip: Chip) -> Self {
        chip.start_period_timer();
        chip.set_period_capture(PERIOD_MS * TICKS_PER_MS);
        Self(chip, TickMillis::new(TICKS_PER_MS, 0).unwrap())
    }

    fn ticks(&self) -> u32 {
        self.0.0.borrow()[1].ticks
    }
}

impl Clock for OneTimerForBoth {
    fn on_period(&mut self) {
        let next = self.ticks().wrapping_add(PERIOD_MS * TICKS_PER_MS);
        self.0.set_period_capture(next);
    }

    fn now_ms(&mut self) -> u32 {
        self.1.update(self.ticks())
    }
}

#[derive(Debug, PartialEq)]
enum Broken {
    /// The clock is off by more than a period.
    Time {
        real_ms: u64,
        now_ms: u32,
    },
    WatchdogReset {
        real_ms: u64,
    },
}

/// Runs the control service from the interrupt for `minutes`. The main loop goes
/// round every 50 ms, and every 2.5 s it masks the interrupt for a flash erase.
fn run(chip: &Chip, clock: &mut impl Clock, minutes: u64) -> Result<(), Broken> {
    let flash = Flash::new(Nor::new());
    let mut service =
        ControlService::start(ProtectionConfig::DEFAULT, flash, StartupCause::PowerOn, 0).unwrap();
    service.set_network_status(NetworkStatus::Searching);
    let mut interrupt = chip.clone();
    let start_ms = chip.real_ms();
    let mut fed_ms = start_ms;
    let mut rounds = 0u64;
    while chip.real_ms() < start_ms + minutes * 60_000 {
        rounds += 1;
        // An erase of 62 ms, now and then the slowest one.
        let masked_us = match rounds % 5_000 {
            0 => 62_000,
            2_500 if rounds % 50_000 == 2_500 => 800_000,
            _ => 0,
        };
        chip.run_us(500 + masked_us);
        let real_ms = chip.real_ms() - start_ms;
        if interrupt.take_period() {
            clock.on_period();
            let now_ms = clock.now_ms();
            if real_ms.abs_diff(now_ms.into()) > PERIOD_MS.into() {
                return Err(Broken::Time { real_ms, now_ms });
            }
            if service.tick(now_ms, false).feed_watchdog {
                fed_ms = chip.real_ms();
            }
        }
        if chip.real_ms() - fed_ms >= WATCHDOG_MS {
            return Err(Broken::WatchdogReset { real_ms });
        }
        if rounds % 100 == 7 {
            let now_ms = clock.now_ms();
            service.note_main_loop(now_ms);
        }
    }
    Ok(())
}

/// Over ten wraps of the clock, from anywhere in its range.
#[test]
fn the_watchdog_is_fed_through_every_wrap_of_the_clock() {
    for first_ticks in [0, 1 << 31, u32::MAX - 5 * TICKS_PER_MS, u32::MAX - 1] {
        let chip = Chip::new(first_ticks);
        let mut clock = ControlClock::new(chip.clone()).unwrap();
        clock.start(PERIOD_MS);
        assert_eq!(run(&chip, &mut clock, 31), Ok(()), "{first_ticks}");
    }
}

/// Opening the stores erases sectors before the interrupt starts.
#[test]
fn the_first_period_ends_in_time_after_a_slow_start() {
    let mut chip = Chip::new(0);
    let mut clock = ControlClock::new(chip.clone()).unwrap();
    chip.run_us(900_000);
    clock.start(PERIOD_MS);
    chip.run_us(9_999);
    assert!(!chip.take_period());
    chip.run_us(1);
    assert!(chip.take_period());
    assert_eq!(clock.now_ms(), 910);
}

/// The fake shows the fault that a chip showed: the plug restarted for ever.
#[test]
fn a_period_timer_is_no_clock() {
    let chip = Chip::new(0);
    let mut clock = OneTimerForBoth::start(chip.clone());
    let broken = run(&chip, &mut clock, 1).unwrap_err();
    assert!(
        matches!(broken, Broken::Time { real_ms, now_ms } if real_ms < 100 && now_ms > 100_000),
        "{broken:?}"
    );
}

#[test]
fn a_capture_value_that_was_passed_takes_a_whole_wrap() {
    let mut chip = Chip::new(0);
    chip.start_period_timer();
    chip.run_us(20_000);
    chip.set_period_capture(PERIOD_MS * TICKS_PER_MS);
    chip.run_us(178_000_000);
    assert!(!chip.take_period());
    chip.run_us(2_000_000);
    assert!(chip.take_period());
}
