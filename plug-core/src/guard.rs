//! The relay decision, run by the control interrupt.
//!
//! [`SafetyGuard`] owns the physical relay state. It sees every meter reading
//! and a steady tick, and neither depends on the main loop: Zigbee scans and
//! joins block that for tens of seconds.
//!
//! - The relay closes only on fresh, consistent readings inside the limits, and
//!   only when its owner confirms that the stored state allows it
//!   ([`SafetyGuard::close_now`]).
//! - A violation opens it after the trip delay, counted from the first bad
//!   reading, whatever the main loop is doing.
//! - Silence or contradictory readings open it too.
//! - Each of these latches a [`Fault`] that only [`SafetyGuard::acknowledge`]
//!   clears.
//!
//! While the relay is open nothing latches: there is no load to protect, and a
//! night of over-voltage must not leave a plug dead that was off anyway.

use crate::ProtectionConfig;

/// Readings inside the limits, without a gap, before the relay may close.
pub const SAFE_READINGS: u8 = 3;
/// Readings inside the limits that end a violation. A load that hovers around
/// a limit must not restart the trip delay with every good reading.
const CLEAN_READINGS: u8 = 2;
/// Contradictory readings in a row that count as a broken meter, unless the
/// meter link already confirmed it.
const IMPLAUSIBLE_READINGS: u8 = 3;
/// A closing relay needs a reading no older than this.
const FRESH_MS: u32 = 3_000;
/// A reading says nothing about what was switched less than this before: the
/// meter shows its last complete 400 ms window, and the answer takes 64 ms.
const METER_WINDOW_MS: u32 = 1_000;
/// A closed relay opens after this long without a plausible reading.
pub const METER_SILENCE_MS: u32 = 10_000;
/// How long an On waits for the meter before it is dropped.
pub const CLOSE_WAIT_MS: u32 = 10_000;
/// The same after a restart. A grid that returns weak must not leave a freezer
/// off for good.
pub const RESTORE_WAIT_MS: u32 = 600_000;
/// Time the relay must be closed without any trouble before a restart may
/// close it again.
pub const SETTLED_MS: u32 = 10_000;

/// Why the relay is latched open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Fault {
    UnderVoltage = 1,
    OverVoltage = 2,
    OverCurrent = 3,
    OverPower = 4,
    /// No reading in time.
    MeterSilent = 5,
    /// Readings that contradict themselves or never change.
    MeterImplausible = 6,
    /// The plug lost power or was reset while a limit was exceeded.
    InterruptedViolation = 7,
    /// The watchdog reset the plug repeatedly.
    RepeatedResets = 8,
    /// The stored state could not be read or written.
    Storage = 9,
}

impl Fault {
    /// `None` for a code this firmware does not know.
    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::UnderVoltage,
            2 => Self::OverVoltage,
            3 => Self::OverCurrent,
            4 => Self::OverPower,
            5 => Self::MeterSilent,
            6 => Self::MeterImplausible,
            7 => Self::InterruptedViolation,
            8 => Self::RepeatedResets,
            9 => Self::Storage,
            _ => return None,
        })
    }
}

/// One plausible meter reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub voltage_mv: u32,
    pub current_ma: u32,
    pub active_power_mw: i32,
    /// Something in the reading is odd, but may still be true: an inrush, for
    /// example. Limits apply to it, but it never helps to close the relay.
    pub suspect: bool,
}

/// Limits exceeded without a break since `since_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Violation {
    fault: Fault,
    since_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Closing {
    until_ms: u32,
    /// After a restart, not a new command.
    restores: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyGuard {
    config: ProtectionConfig,
    relay_on: bool,
    /// An On that still waits for the meter.
    closing: Option<Closing>,
    latched: Option<Fault>,
    violation: Option<Violation>,
    last_reading_ms: u32,
    safe_readings: u8,
    implausible_readings: u8,
    /// The last reading was suspect.
    suspect: bool,
    /// The last reading was at most half of the allowed current.
    low_load: bool,
    /// A reading has shown the relay as it is now.
    measured: bool,
    /// The next reading may have been requested before the relay opened.
    in_flight: bool,
    /// Last moment that was not healthy.
    trouble_ms: u32,
    closed_ms: u32,
}

impl SafetyGuard {
    /// The relay is open.
    pub const fn new(config: ProtectionConfig, now_ms: u32) -> Self {
        Self {
            config,
            relay_on: false,
            closing: None,
            latched: None,
            violation: None,
            // Not fresh: no reading arrived yet.
            last_reading_ms: now_ms.wrapping_sub(FRESH_MS),
            safe_readings: 0,
            implausible_readings: 0,
            suspect: false,
            low_load: false,
            measured: false,
            in_flight: false,
            trouble_ms: now_ms,
            closed_ms: now_ms,
        }
    }

    /// The level to drive.
    pub const fn relay_on(&self) -> bool {
        self.relay_on
    }

    /// The relay is on, or will be as soon as the meter allows it.
    pub const fn wants_on(&self) -> bool {
        self.relay_on || self.closing.is_some()
    }

    pub const fn fault(&self) -> Option<Fault> {
        self.latched
    }

    /// The fault a restart at this moment must find: a latched one, or a
    /// current, power or voltage above its limit that has not tripped yet.
    ///
    /// Under-voltage counts only once it tripped. Every power cut looks like
    /// one while the supply runs down.
    pub const fn inhibit(&self) -> Option<Fault> {
        match (self.latched, self.violation) {
            (Some(fault), _) => Some(fault),
            (None, Some(violation))
                if self.relay_on && !matches!(violation.fault, Fault::UnderVoltage) =>
            {
                Some(Fault::InterruptedViolation)
            }
            _ => None,
        }
    }

    /// A stored "on" is still true: the relay is closed, or waits to close
    /// after a restart, and nothing speaks against closing it again.
    pub const fn keeps_on(&self) -> bool {
        let restoring = matches!(self.closing, Some(Closing { restores: true, .. }));
        (self.relay_on || restoring) && self.inhibit().is_none()
    }

    /// The relay has been closed for long enough, without any trouble, to be
    /// stored as "on".
    pub const fn is_settled(&self, now_ms: u32) -> bool {
        self.is_clean(now_ms)
            && now_ms.wrapping_sub(self.closed_ms) >= SETTLED_MS
            && self.healthy_ms(now_ms) >= SETTLED_MS
    }

    /// The relay is closed, the meter answers without anything odd, and no
    /// limit of any kind is exceeded.
    pub const fn is_clean(&self, now_ms: u32) -> bool {
        self.relay_on && self.healthy_now(now_ms)
    }

    /// The relay is closed, everything [is clean](Self::is_clean), and the last
    /// reading is at most `age_ms` old: the next one is still far away. A
    /// reading from before the relay closed does not count.
    pub const fn has_just_read(&self, now_ms: u32, age_ms: u32) -> bool {
        self.is_clean(now_ms)
            && self.measured
            && now_ms.wrapping_sub(self.last_reading_ms) <= age_ms
    }

    /// The last reading shows at most half of the allowed current.
    pub const fn is_load_low(&self) -> bool {
        self.low_load
    }

    /// Whether a reading has arrived that shows the relay as it is now.
    pub const fn is_measured(&self) -> bool {
        self.measured
    }

    /// How long the meter has worked without a violation, a fault or a suspect
    /// reading.
    pub const fn healthy_ms(&self, now_ms: u32) -> u32 {
        now_ms.wrapping_sub(self.trouble_ms)
    }

    const fn healthy_now(&self, now_ms: u32) -> bool {
        self.latched.is_none()
            && self.violation.is_none()
            && self.implausible_readings == 0
            && !self.suspect
            && now_ms.wrapping_sub(self.last_reading_ms) < FRESH_MS
    }

    /// The meter gives no usable readings.
    pub const fn meter_lost(&self, now_ms: u32) -> bool {
        self.implausible_readings >= IMPLAUSIBLE_READINGS
            || now_ms.wrapping_sub(self.last_reading_ms) >= METER_SILENCE_MS
    }

    pub const fn on_reading(&mut self, now_ms: u32, reading: Reading) {
        self.last_reading_ms = now_ms;
        self.implausible_readings = 0;
        self.suspect = reading.suspect;
        self.measured |= if self.relay_on {
            now_ms.wrapping_sub(self.closed_ms) >= METER_WINDOW_MS
        } else {
            !self.in_flight
        };
        self.in_flight = false;
        self.low_load = reading.current_ma <= self.config.max_current_ma >> 1;
        let Some(fault) = self.config.violation(reading) else {
            self.safe_readings = if reading.suspect {
                0
            } else {
                self.safe_readings.saturating_add(1)
            };
            if self.safe_readings >= CLEAN_READINGS {
                self.violation = None;
            }
            return;
        };
        self.safe_readings = 0;
        self.violation = Some(match self.violation {
            // One delay for all limits, and an overload seen once is not
            // forgotten because the voltage then sags.
            Some(Violation {
                fault: seen,
                since_ms,
            }) => Violation {
                fault: if matches!(fault, Fault::UnderVoltage) {
                    seen
                } else {
                    fault
                },
                since_ms,
            },
            None => Violation {
                fault,
                since_ms: now_ms,
            },
        });
    }

    /// A reading arrived that cannot be true. `confirmed`: the meter link has
    /// watched this for several readings already, so the relay opens at once.
    pub const fn on_implausible(&mut self, confirmed: bool) {
        self.safe_readings = 0;
        self.implausible_readings = if confirmed {
            IMPLAUSIBLE_READINGS
        } else {
            self.implausible_readings.saturating_add(1)
        };
        if self.relay_on && self.implausible_readings >= IMPLAUSIBLE_READINGS {
            self.latch(Fault::MeterImplausible);
        }
    }

    /// The meter did not answer in time. Silence has its own deadline; here it
    /// only breaks the row of readings that closing needs.
    pub const fn on_lost(&mut self) {
        self.safe_readings = 0;
    }

    /// Enforce every deadline. This only ever opens the relay.
    pub const fn tick(&mut self, now_ms: u32) {
        let silent_ms = now_ms.wrapping_sub(self.last_reading_ms);
        if silent_ms >= FRESH_MS {
            self.safe_readings = 0;
        }
        if self.relay_on {
            if let Some(violation) = self.violation
                && now_ms.wrapping_sub(violation.since_ms) >= self.config.trip_delay_ms
            {
                self.latch(violation.fault);
            } else if silent_ms >= METER_SILENCE_MS {
                self.latch(Fault::MeterSilent);
            }
        } else if silent_ms > i32::MAX as u32 {
            // Weeks of silence with the relay open: keep the age out of the
            // clock's wrap.
            self.last_reading_ms = now_ms.wrapping_sub(METER_SILENCE_MS);
        }
        if !self.healthy_now(now_ms) {
            self.trouble_ms = now_ms;
        }

        if let Some(closing) = self.closing
            && !self.may_close()
            && now_ms.wrapping_sub(closing.until_ms) <= i32::MAX as u32
        {
            self.closing = None;
        }
    }

    /// The relay should close, and the meter allows it.
    pub const fn is_ready_to_close(&self) -> bool {
        self.closing.is_some() && self.may_close()
    }

    /// Close the relay if it [is ready](Self::is_ready_to_close).
    ///
    /// Before this call the stored state must stop saying that a restart may
    /// close the relay. A load whose start makes the supply collapse would
    /// otherwise be connected again and again.
    pub const fn close_now(&mut self, now_ms: u32) {
        if self.is_ready_to_close() {
            self.closing = None;
            self.relay_on = true;
            self.closed_ms = now_ms;
            self.measured = false;
            self.low_load = false;
        }
    }

    /// Switch the relay: off at once, on as soon as it
    /// [is ready](Self::is_ready_to_close). `false` means an On was refused: a fault is latched,
    /// a limit is exceeded, or the meter contradicts itself.
    pub const fn request(&mut self, now_ms: u32, on: bool) -> bool {
        if !on {
            self.open();
            return true;
        }
        if self.latched.is_some() || self.violation.is_some() || self.implausible_readings != 0 {
            return self.relay_on;
        }
        self.close(now_ms, CLOSE_WAIT_MS, false);
        true
    }

    /// Close the relay after a restart, once the meter allows it.
    pub const fn restore(&mut self, now_ms: u32) {
        if self.latched.is_none() {
            self.close(now_ms, RESTORE_WAIT_MS, true);
        }
    }

    const fn close(&mut self, now_ms: u32, wait_ms: u32, restores: bool) {
        if !self.relay_on {
            self.closing = Some(Closing {
                until_ms: now_ms.wrapping_add(wait_ms),
                restores,
            });
        }
    }

    /// Open the relay and hold it open until [`acknowledge`](Self::acknowledge).
    pub const fn latch(&mut self, fault: Fault) {
        self.open();
        self.latched = Some(fault);
    }

    /// Clear a latched fault. The relay stays open; closing it takes a new
    /// request and new readings.
    pub const fn acknowledge(&mut self) {
        self.latched = None;
        self.violation = None;
        self.safe_readings = 0;
        self.implausible_readings = 0;
    }

    const fn open(&mut self) {
        if self.relay_on {
            self.measured = false;
            self.in_flight = true;
        }
        self.relay_on = false;
        self.closing = None;
    }

    const fn may_close(&self) -> bool {
        self.latched.is_none()
            && self.violation.is_none()
            && self.implausible_readings == 0
            && self.safe_readings >= SAFE_READINGS
    }
}

/// How the chip started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupCause {
    PowerOn,
    /// Reset without losing power. Nothing in the firmware resets the chip on
    /// purpose, so this was the watchdog.
    Reset {
        /// The last interrupt saw the relay closed and nothing wrong.
        was_clean: bool,
    },
}

/// Two scratch bytes that a watchdog reset keeps and a power cycle clears.
///
/// The interrupt keeps [`CLEAN`](Self::CLEAN) there exactly while the relay is
/// closed and nothing is wrong. Any other value, readable or not, means "do
/// not close again".
pub struct RetainedMark;

impl RetainedMark {
    pub const CLEAN: [u8; 2] = [0xA6, 0x59];
    pub const OTHER: [u8; 2] = [0x3C, 0xC3];

    pub const fn of(clean: bool) -> [u8; 2] {
        if clean { Self::CLEAN } else { Self::OTHER }
    }

    /// `watchdog_flag` is the hardware's own record of a watchdog reset, `None`
    /// if it cannot be read. A reset it does not confirm is never clean, and a
    /// missing mark does not turn a confirmed one into a power-on.
    pub const fn startup_cause(watchdog_flag: bool, mark: [u8; 2]) -> StartupCause {
        match (watchdog_flag, mark) {
            (false, [0, 0]) => StartupCause::PowerOn,
            (flag, [first, second]) => StartupCause::Reset {
                was_clean: flag && first == Self::CLEAN[0] && second == Self::CLEAN[1],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: ProtectionConfig = ProtectionConfig::DEFAULT;
    const GOOD: Reading = Reading {
        voltage_mv: 230_000,
        current_ma: 1_000,
        active_power_mw: 230_000,
        suspect: false,
    };
    const OVERLOAD: Reading = Reading {
        current_ma: 20_000,
        ..GOOD
    };
    const SAG: Reading = Reading {
        voltage_mv: 170_000,
        ..GOOD
    };
    /// A stalled motor: the load pulls the supply down.
    const SAG_AND_OVERLOAD: Reading = Reading {
        voltage_mv: 170_000,
        current_ma: 20_000,
        active_power_mw: 3_000_000,
        suspect: false,
    };

    struct Sim {
        guard: SafetyGuard,
        now_ms: u32,
    }

    impl Sim {
        fn new() -> Self {
            Self::at(0)
        }

        fn at(now_ms: u32) -> Self {
            Self {
                guard: SafetyGuard::new(CONFIG, now_ms),
                now_ms,
            }
        }

        fn closed() -> Self {
            let mut sim = Self::new();
            sim.run(3_000, Some(GOOD));
            assert!(sim.guard.request(sim.now_ms, true));
            sim.guard.close_now(sim.now_ms);
            assert!(sim.guard.relay_on());
            sim
        }

        /// 10 ms ticks with a reading every second.
        fn run(&mut self, duration_ms: u32, reading: Option<Reading>) {
            for _ in 0..duration_ms / 10 {
                self.now_ms = self.now_ms.wrapping_add(10);
                if self.now_ms.is_multiple_of(1_000)
                    && let Some(reading) = reading
                {
                    self.guard.on_reading(self.now_ms, reading);
                }
                self.guard.tick(self.now_ms);
                self.guard.close_now(self.now_ms);
            }
        }
    }

    #[test]
    fn closing_waits_for_three_readings_in_a_row() {
        let mut sim = Sim::new();
        assert!(sim.guard.request(0, true));
        sim.run(2_990, Some(GOOD));
        assert!(!sim.guard.relay_on() && sim.guard.wants_on());
        sim.run(10, Some(GOOD));
        assert!(sim.guard.relay_on());

        // A lost answer or a contradictory one starts the row again.
        let suspect = |guard: &mut SafetyGuard| {
            guard.on_reading(
                2_000,
                Reading {
                    suspect: true,
                    ..GOOD
                },
            )
        };
        let spoils: [fn(&mut SafetyGuard); 3] = [
            SafetyGuard::on_lost,
            |guard| guard.on_implausible(false),
            suspect,
        ];
        for spoil in spoils {
            let mut sim = Sim::new();
            sim.run(2_000, Some(GOOD));
            spoil(&mut sim.guard);
            sim.run(2_000, Some(GOOD));
            assert!(sim.guard.request(sim.now_ms, true));
            assert!(!sim.guard.relay_on());
            sim.run(1_000, Some(GOOD));
            assert!(sim.guard.relay_on());
        }
    }

    #[test]
    fn an_on_that_never_gets_readings_is_dropped() {
        let mut sim = Sim::new();
        assert!(sim.guard.request(0, true));
        sim.run(CLOSE_WAIT_MS, None);
        assert!(!sim.guard.wants_on());
        sim.run(5_000, Some(GOOD));
        assert!(!sim.guard.relay_on());

        // After a restart it waits for a weak grid.
        let mut sim = Sim::new();
        sim.guard.restore(0);
        sim.run(RESTORE_WAIT_MS - 10_000, Some(SAG));
        assert!(!sim.guard.relay_on() && sim.guard.wants_on());
        sim.run(4_000, Some(GOOD));
        assert!(sim.guard.relay_on());
    }

    #[test]
    fn a_violation_trips_five_seconds_after_the_first_bad_reading() {
        for (reading, fault) in [
            (OVERLOAD, Fault::OverCurrent),
            (SAG, Fault::UnderVoltage),
            (SAG_AND_OVERLOAD, Fault::OverCurrent),
            (
                Reading {
                    voltage_mv: 261_000,
                    ..GOOD
                },
                Fault::OverVoltage,
            ),
            (
                Reading {
                    active_power_mw: 3_700_000,
                    ..GOOD
                },
                Fault::OverPower,
            ),
        ] {
            let mut sim = Sim::closed();
            sim.run(1_000 + CONFIG.trip_delay_ms - 10, Some(reading));
            assert!(sim.guard.relay_on(), "{fault:?}");
            sim.run(10, Some(reading));
            assert!(!sim.guard.relay_on());
            assert_eq!(sim.guard.fault(), Some(fault));
        }
    }

    #[test]
    fn one_good_reading_does_not_restart_the_delay_but_two_end_it() {
        let mut sim = Sim::closed();
        for _ in 0..2 {
            sim.run(1_000, Some(OVERLOAD));
            sim.run(1_000, Some(GOOD));
        }
        sim.run(2_000, Some(OVERLOAD));
        assert_eq!(sim.guard.fault(), Some(Fault::OverCurrent));

        let mut sim = Sim::closed();
        for _ in 0..10 {
            sim.run(2_000, Some(OVERLOAD));
            sim.run(2_000, Some(GOOD));
        }
        assert!(sim.guard.relay_on());
    }

    /// An overload must inhibit a restart from its first reading on, also when
    /// it pulls the voltage below its own limit.
    #[test]
    fn an_overload_inhibits_a_restart_at_any_voltage() {
        for reading in [OVERLOAD, SAG_AND_OVERLOAD] {
            let mut sim = Sim::closed();
            sim.run(1_000, Some(reading));
            assert!(sim.guard.relay_on());
            assert_eq!(sim.guard.inhibit(), Some(Fault::InterruptedViolation));
            assert!(!sim.guard.keeps_on());
            // A sag that follows does not hide it.
            sim.run(1_000, Some(SAG));
            assert_eq!(sim.guard.inhibit(), Some(Fault::InterruptedViolation));
        }
        let mut sim = Sim::closed();
        sim.run(1_000, Some(SAG));
        assert_eq!(sim.guard.inhibit(), None, "every power cut looks like this");
        assert!(sim.guard.keeps_on());
        assert!(!sim.guard.is_clean(sim.now_ms), "but it is not clean");
    }

    #[test]
    fn a_silent_or_contradictory_meter_opens_the_relay() {
        let mut sim = Sim::closed();
        sim.run(METER_SILENCE_MS - 10, None);
        assert!(sim.guard.relay_on());
        assert!(!sim.guard.is_clean(sim.now_ms));
        sim.run(10, None);
        assert_eq!(sim.guard.fault(), Some(Fault::MeterSilent));

        let mut sim = Sim::closed();
        sim.guard.on_implausible(false);
        sim.guard.on_implausible(false);
        assert!(sim.guard.relay_on());
        sim.guard.on_implausible(false);
        assert_eq!(sim.guard.fault(), Some(Fault::MeterImplausible));
        assert!(!sim.guard.relay_on());

        let mut sim = Sim::closed();
        sim.guard.on_implausible(true);
        assert_eq!(sim.guard.fault(), Some(Fault::MeterImplausible));
    }

    #[test]
    fn a_suspect_reading_is_measured_against_the_limits_but_proves_nothing() {
        let suspect = |reading| Reading {
            suspect: true,
            ..reading
        };
        let mut sim = Sim::new();
        assert!(sim.guard.request(0, true));
        sim.run(CLOSE_WAIT_MS, Some(suspect(GOOD)));
        assert!(!sim.guard.wants_on());

        let mut sim = Sim::closed();
        sim.run(20_000, Some(suspect(GOOD)));
        assert!(sim.guard.relay_on(), "the meter link decides when it ends");
        assert!(!sim.guard.is_clean(sim.now_ms) && !sim.guard.is_settled(sim.now_ms));
        assert_eq!(sim.guard.healthy_ms(sim.now_ms), 0);
        // Good running starts with the first sound reading, not before.
        sim.run(SETTLED_MS, Some(GOOD));
        assert!(!sim.guard.is_settled(sim.now_ms));
        sim.run(1_000, Some(GOOD));
        assert!(sim.guard.is_settled(sim.now_ms));
        sim.run(1_000, Some(OVERLOAD));
        sim.run(5_000, Some(suspect(GOOD)));
        assert_eq!(sim.guard.fault(), Some(Fault::OverCurrent));
    }

    #[test]
    fn a_fault_refuses_every_on_until_acknowledged() {
        let mut sim = Sim::closed();
        sim.run(7_000, Some(OVERLOAD));
        sim.run(5_000, Some(GOOD));
        assert!(!sim.guard.request(sim.now_ms, true));
        sim.guard.restore(sim.now_ms);
        assert!(!sim.guard.wants_on());
        sim.guard.acknowledge();
        assert!(!sim.guard.wants_on());
        assert!(sim.guard.request(sim.now_ms, true));
        assert!(!sim.guard.relay_on(), "needs new readings");
        sim.run(3_000, Some(GOOD));
        assert!(sim.guard.relay_on());
    }

    #[test]
    fn on_is_refused_while_a_limit_is_exceeded_and_nothing_latches_when_open() {
        let mut sim = Sim::new();
        sim.run(60_000, Some(SAG));
        assert_eq!(sim.guard.fault(), None);
        assert_eq!(sim.guard.inhibit(), None);
        assert!(!sim.guard.request(sim.now_ms, true));
    }

    #[test]
    fn the_relay_settles_after_ten_undisturbed_seconds() {
        let mut sim = Sim::closed();
        sim.run(SETTLED_MS - 10, Some(GOOD));
        assert!(!sim.guard.is_settled(sim.now_ms));
        sim.run(10, Some(GOOD));
        assert!(sim.guard.is_settled(sim.now_ms));
        // Any violation starts it again.
        sim.run(1_000, Some(SAG));
        assert!(!sim.guard.is_settled(sim.now_ms));
        sim.run(2_000 + SETTLED_MS - 20, Some(GOOD));
        assert!(!sim.guard.is_settled(sim.now_ms));
        sim.run(10, Some(GOOD));
        assert!(sim.guard.is_settled(sim.now_ms));
    }

    #[test]
    fn health_needs_a_working_meter_even_with_the_relay_open() {
        let mut sim = Sim::new();
        sim.run(100_000, None);
        assert_eq!(sim.guard.healthy_ms(sim.now_ms), 0);
        sim.run(61_000, Some(GOOD));
        assert_eq!(sim.guard.healthy_ms(sim.now_ms), 60_010);
    }

    #[test]
    fn every_deadline_survives_the_clock_wrap() {
        let start = u32::MAX - 4_295;
        let mut sim = Sim::at(start - start % 1_000);
        sim.run(3_000, Some(GOOD));
        assert!(sim.guard.request(sim.now_ms, true));
        sim.guard.close_now(sim.now_ms);
        for _ in 0..6 {
            sim.guard.on_reading(sim.now_ms, OVERLOAD);
            sim.run(1_000, None);
        }
        assert_eq!(sim.guard.fault(), Some(Fault::OverCurrent));
    }

    #[test]
    fn only_a_confirmed_watchdog_reset_with_a_whole_mark_is_clean() {
        use StartupCause::{PowerOn, Reset};
        let clean = RetainedMark::CLEAN;
        for (flag, mark, expected) in [
            (false, [0, 0], PowerOn),
            (true, clean, Reset { was_clean: true }),
            (false, clean, Reset { was_clean: false }),
            (true, [0, 0], Reset { was_clean: false }),
            (true, RetainedMark::OTHER, Reset { was_clean: false }),
            (
                true,
                [clean[0], RetainedMark::OTHER[1]],
                Reset { was_clean: false },
            ),
            (true, [0xFF, 0xFF], Reset { was_clean: false }),
        ] {
            assert_eq!(RetainedMark::startup_cause(flag, mark), expected);
        }
    }
}
