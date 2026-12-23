//! The relay decision, run by the control interrupt.
//!
//! [`SafetyGuard`] owns the physical relay state. It sees every meter reading
//! and a steady tick, and neither depends on the main loop: Zigbee scans and
//! joins block that for tens of seconds.
//!
//! - The relay closes only on fresh, consistent readings inside the limits.
//! - A violation opens it after the trip delay, counted from the first bad
//!   reading, whatever the main loop is doing.
//! - Silence or contradictory readings open it too.
//! - Each of these latches a [`Fault`] that only [`SafetyGuard::acknowledge`]
//!   clears. The main loop stores it, so it survives a power cut.
//!
//! While the relay is open nothing latches: there is no load to protect, and a
//! night of over-voltage must not leave a plug dead that was off anyway.

use crate::ProtectionConfig;

/// Readings inside the limits, without a gap, before the relay may close.
pub const SAFE_READINGS: u8 = 3;
/// Readings inside the limits that end a violation. A load that hovers around
/// a limit must not restart the trip delay with every good reading.
const CLEAN_READINGS: u8 = 2;
/// Contradictory readings in a row that count as a broken meter.
const IMPLAUSIBLE_READINGS: u8 = 3;
/// A closing relay needs a reading no older than this.
const FRESH_MS: u32 = 3_000;
/// A closed relay opens after this long without a plausible reading.
pub const METER_SILENCE_MS: u32 = 10_000;
/// How long an On waits for the meter before it is dropped.
pub const CLOSE_WAIT_MS: u32 = 10_000;
/// The same for the relay state before a restart. A grid that returns weak
/// must not leave a freezer off for good.
pub const RESTORE_WAIT_MS: u32 = 600_000;
/// A violation that ended is still stored as a risk for this long, which
/// bounds the flash writes of a load that hovers around a limit.
const RISK_HOLD_MS: u32 = 60_000;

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
    /// The stored state could not be read.
    StateUnreadable = 9,
}

impl Fault {
    /// Stored code; 0 means no fault.
    pub const fn code(fault: Option<Self>) -> u8 {
        match fault {
            Some(fault) => fault as u8,
            None => 0,
        }
    }

    /// `Err` for a code this firmware does not know.
    pub const fn from_code(code: u8) -> Result<Option<Self>, UnknownFault> {
        Ok(Some(match code {
            0 => return Ok(None),
            1 => Self::UnderVoltage,
            2 => Self::OverVoltage,
            3 => Self::OverCurrent,
            4 => Self::OverPower,
            5 => Self::MeterSilent,
            6 => Self::MeterImplausible,
            7 => Self::InterruptedViolation,
            8 => Self::RepeatedResets,
            9 => Self::StateUnreadable,
            _ => return Err(UnknownFault),
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownFault;

/// One plausible meter reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub voltage_mv: u32,
    pub current_ma: u32,
    pub active_power_mw: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Violation {
    fault: Fault,
    since_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyGuard {
    config: ProtectionConfig,
    relay_on: bool,
    /// An accepted On that still waits for the meter, with its deadline.
    closing_until_ms: Option<u32>,
    latched: Option<Fault>,
    violation: Option<Violation>,
    /// Last violation that must not be forgotten by a power cut.
    risk_seen_ms: Option<u32>,
    last_reading_ms: u32,
    safe_readings: u8,
    implausible_readings: u8,
}

impl SafetyGuard {
    /// The relay is open.
    pub const fn new(config: ProtectionConfig, now_ms: u32) -> Self {
        Self {
            config,
            relay_on: false,
            closing_until_ms: None,
            latched: None,
            violation: None,
            risk_seen_ms: None,
            last_reading_ms: now_ms,
            safe_readings: 0,
            implausible_readings: 0,
        }
    }

    /// The level to drive.
    pub const fn relay_on(&self) -> bool {
        self.relay_on
    }

    /// The relay is on, or will be as soon as the meter allows it.
    pub const fn wants_on(&self) -> bool {
        self.relay_on || self.closing_until_ms.is_some()
    }

    pub const fn fault(&self) -> Option<Fault> {
        self.latched
    }

    /// A limit is, or was a moment ago, exceeded with the relay closed. Losing
    /// power now must not lead to a silent restart.
    ///
    /// Under-voltage is left out: every power cut looks like one while the
    /// supply runs down, and the plug would stay off after each of them.
    pub const fn at_risk(&self) -> bool {
        self.risk_seen_ms.is_some()
    }

    /// The meter gives no usable readings.
    pub const fn meter_lost(&self, now_ms: u32) -> bool {
        self.implausible_readings >= IMPLAUSIBLE_READINGS
            || now_ms.wrapping_sub(self.last_reading_ms) >= METER_SILENCE_MS
    }

    pub const fn on_reading(&mut self, now_ms: u32, reading: Reading) {
        self.last_reading_ms = now_ms;
        self.implausible_readings = 0;
        let Some(fault) = self.config.violation(reading) else {
            self.safe_readings = self.safe_readings.saturating_add(1);
            if self.safe_readings >= CLEAN_READINGS {
                self.violation = None;
            }
            return;
        };
        self.safe_readings = 0;
        let since_ms = match self.violation {
            Some(violation) => violation.since_ms,
            None => now_ms,
        };
        self.violation = Some(Violation { fault, since_ms });
        if self.relay_on && !matches!(fault, Fault::UnderVoltage) {
            self.risk_seen_ms = Some(now_ms);
        }
    }

    /// A reading arrived that cannot be true.
    pub const fn on_implausible(&mut self) {
        self.safe_readings = 0;
        self.implausible_readings = self.implausible_readings.saturating_add(1);
        if self.relay_on && self.implausible_readings >= IMPLAUSIBLE_READINGS {
            self.latch(Fault::MeterImplausible);
        }
    }

    /// Enforce every deadline.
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

        if let Some(seen_ms) = self.risk_seen_ms
            && self.violation.is_none()
            && now_ms.wrapping_sub(seen_ms) >= RISK_HOLD_MS
        {
            self.risk_seen_ms = None;
        }

        if let Some(until_ms) = self.closing_until_ms {
            if self.may_close() {
                self.closing_until_ms = None;
                self.relay_on = true;
            } else if now_ms.wrapping_sub(until_ms) <= i32::MAX as u32 {
                self.closing_until_ms = None;
            }
        }
    }

    /// Switch the relay. `false` means an On was refused: a fault is latched,
    /// a limit is exceeded, or the meter contradicts itself.
    pub const fn request(&mut self, now_ms: u32, on: bool) -> bool {
        if !on {
            self.open();
            return true;
        }
        if self.latched.is_some() || self.violation.is_some() || self.implausible_readings != 0 {
            return self.relay_on;
        }
        self.close(now_ms, CLOSE_WAIT_MS);
        true
    }

    /// Close the relay again after a restart, once the meter allows it.
    pub const fn restore(&mut self, now_ms: u32) {
        if self.latched.is_none() {
            self.close(now_ms, RESTORE_WAIT_MS);
        }
    }

    const fn close(&mut self, now_ms: u32, wait_ms: u32) {
        if self.relay_on {
            return;
        }
        if self.may_close() {
            self.relay_on = true;
        } else {
            self.closing_until_ms = Some(now_ms.wrapping_add(wait_ms));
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
        self.relay_on = false;
        self.closing_until_ms = None;
        self.risk_seen_ms = None;
    }

    const fn may_close(&self) -> bool {
        self.latched.is_none()
            && self.violation.is_none()
            && self.implausible_readings == 0
            && self.safe_readings >= SAFE_READINGS
    }
}

/// What the plug knows about its last life when it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupCause {
    PowerOn,
    /// The chip was reset without losing power. Nothing in the firmware resets
    /// it on purpose, so this was the watchdog.
    WatchdogReset {
        fault: Option<Fault>,
        at_risk: bool,
    },
}

/// Guard state in two scratch bytes that only a power cycle clears.
///
/// The interrupt updates them, so a watchdog reset cannot lose a trip the main
/// loop had no time to store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetainedMark(u8);

impl RetainedMark {
    const VALID: u8 = 0x80;
    const AT_RISK: u8 = 0x40;
    const FAULT: u8 = 0x0F;

    pub const fn of(guard: &SafetyGuard) -> Self {
        let risk = if guard.at_risk() { Self::AT_RISK } else { 0 };
        Self(Self::VALID | risk | Fault::code(guard.latched))
    }

    /// The value and its complement.
    pub const fn bytes(self) -> [u8; 2] {
        [self.0, !self.0]
    }

    /// Both bytes are zero after a power cycle. Anything else that does not
    /// verify is a reset with unknown state, and is treated as a fault.
    pub const fn startup_cause(bytes: [u8; 2]) -> StartupCause {
        let [value, complement] = bytes;
        if value == 0 && complement == 0 {
            return StartupCause::PowerOn;
        }
        if value != !complement || value & Self::VALID == 0 {
            return StartupCause::WatchdogReset {
                fault: Some(Fault::StateUnreadable),
                at_risk: false,
            };
        }
        StartupCause::WatchdogReset {
            fault: match Fault::from_code(value & Self::FAULT) {
                Ok(fault) => fault,
                Err(UnknownFault) => Some(Fault::StateUnreadable),
            },
            at_risk: value & Self::AT_RISK != 0,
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
    };
    const OVERLOAD: Reading = Reading {
        current_ma: 20_000,
        ..GOOD
    };
    const HIGH_VOLTAGE: Reading = Reading {
        voltage_mv: 261_000,
        ..GOOD
    };
    const LOW_VOLTAGE: Reading = Reading {
        voltage_mv: 170_000,
        ..GOOD
    };

    /// The interrupt: a tick every 10 ms and a reading every second.
    struct Interrupt {
        guard: SafetyGuard,
        now_ms: u32,
    }

    impl Interrupt {
        fn at(now_ms: u32) -> Self {
            Self {
                guard: SafetyGuard::new(CONFIG, now_ms),
                now_ms,
            }
        }

        fn closed() -> Self {
            let mut interrupt = Self::at(0);
            assert!(interrupt.guard.request(0, true));
            interrupt.run(3_000, Some(GOOD));
            assert!(interrupt.guard.relay_on());
            interrupt
        }

        fn run(&mut self, duration_ms: u32, reading: Option<Reading>) {
            for _ in 0..duration_ms / 10 {
                self.now_ms = self.now_ms.wrapping_add(10);
                if self.now_ms.is_multiple_of(1_000)
                    && let Some(reading) = reading
                {
                    self.guard.on_reading(self.now_ms, reading);
                }
                self.guard.tick(self.now_ms);
            }
        }

        fn request(&mut self, on: bool) -> bool {
            self.guard.request(self.now_ms, on)
        }
    }

    #[test]
    fn the_relay_closes_only_after_consecutive_fresh_safe_readings() {
        let mut interrupt = Interrupt::at(0);
        assert!(interrupt.request(true));
        assert!(!interrupt.guard.relay_on());
        interrupt.run(2_990, Some(GOOD));
        assert!(!interrupt.guard.relay_on(), "two readings are not enough");
        interrupt.run(10, Some(GOOD));
        assert!(interrupt.guard.relay_on());

        // Old readings do not count.
        interrupt.request(false);
        interrupt.run(4_000, None);
        assert!(interrupt.request(true));
        assert!(!interrupt.guard.relay_on());
    }

    #[test]
    fn an_on_that_never_gets_a_safe_reading_is_dropped() {
        let mut interrupt = Interrupt::at(0);
        interrupt.request(true);
        interrupt.run(CLOSE_WAIT_MS - 10, None);
        assert!(interrupt.guard.wants_on());
        interrupt.run(10, None);
        assert!(!interrupt.guard.wants_on());
        interrupt.run(10_000, Some(GOOD));
        assert!(!interrupt.guard.relay_on());
        assert_eq!(interrupt.guard.fault(), None);
    }

    #[test]
    fn a_violation_trips_after_its_own_delay_without_further_readings() {
        for (reading, fault) in [
            (OVERLOAD, Fault::OverCurrent),
            (HIGH_VOLTAGE, Fault::OverVoltage),
            (LOW_VOLTAGE, Fault::UnderVoltage),
            (
                Reading {
                    active_power_mw: 3_700_000,
                    ..GOOD
                },
                Fault::OverPower,
            ),
        ] {
            let mut interrupt = Interrupt::closed();
            interrupt.run(1_000, Some(reading));
            // The meter goes silent right after the first bad reading.
            interrupt.run(CONFIG.trip_delay_ms - 10, None);
            assert!(interrupt.guard.relay_on());
            interrupt.run(10, None);
            assert!(!interrupt.guard.relay_on());
            assert_eq!(interrupt.guard.fault(), Some(fault));
        }
    }

    #[test]
    fn a_load_that_hovers_around_the_limit_still_trips() {
        let mut interrupt = Interrupt::closed();
        for second in 0..6 {
            interrupt.run(1_000, Some(if second % 2 == 0 { OVERLOAD } else { GOOD }));
        }
        assert_eq!(interrupt.guard.fault(), Some(Fault::OverCurrent));
    }

    #[test]
    fn a_short_peak_does_not_trip() {
        let mut interrupt = Interrupt::closed();
        interrupt.run(2_000, Some(OVERLOAD));
        interrupt.run(60_000, Some(GOOD));
        assert!(interrupt.guard.relay_on());
        assert_eq!(interrupt.guard.fault(), None);
    }

    #[test]
    fn an_on_is_refused_while_a_limit_is_exceeded() {
        let mut interrupt = Interrupt::at(0);
        interrupt.run(4_000, Some(HIGH_VOLTAGE));
        assert!(!interrupt.request(true));
        assert!(!interrupt.guard.wants_on());

        // The same with the relay closed first, then switched off and on.
        let mut interrupt = Interrupt::closed();
        interrupt.run(1_000, Some(HIGH_VOLTAGE));
        assert!(interrupt.request(false));
        assert!(!interrupt.request(true));
        interrupt.run(3_000, Some(GOOD));
        assert!(interrupt.request(true));
        assert!(interrupt.guard.relay_on());
    }

    #[test]
    fn a_limit_exceeded_with_the_relay_open_latches_nothing() {
        for reading in [HIGH_VOLTAGE, LOW_VOLTAGE] {
            let mut interrupt = Interrupt::at(0);
            interrupt.run(3_600_000, Some(reading));
            assert_eq!(interrupt.guard.fault(), None);
            assert!(!interrupt.guard.at_risk());
            interrupt.run(3_000, Some(GOOD));
            assert!(interrupt.request(true));
            assert!(interrupt.guard.relay_on());
        }
    }

    #[test]
    fn silence_opens_a_closed_relay_and_latches() {
        let mut interrupt = Interrupt::closed();
        interrupt.run(METER_SILENCE_MS - 10, None);
        assert!(interrupt.guard.relay_on());
        interrupt.run(10, None);
        assert_eq!(interrupt.guard.fault(), Some(Fault::MeterSilent));
        assert!(!interrupt.guard.relay_on());
    }

    #[test]
    fn contradictory_readings_open_a_closed_relay_and_block_an_open_one() {
        let mut interrupt = Interrupt::closed();
        interrupt.guard.on_implausible();
        interrupt.guard.on_implausible();
        interrupt.run(1_000, Some(GOOD));
        assert!(interrupt.guard.relay_on(), "two glitches are tolerated");
        for _ in 0..3 {
            interrupt.guard.on_implausible();
        }
        assert_eq!(interrupt.guard.fault(), Some(Fault::MeterImplausible));

        interrupt.guard.acknowledge();
        interrupt.guard.on_implausible();
        assert!(!interrupt.request(true));
    }

    #[test]
    fn a_latched_fault_ignores_requests_until_it_is_acknowledged() {
        let mut interrupt = Interrupt::closed();
        interrupt.run(6_000, Some(OVERLOAD));
        assert_eq!(interrupt.guard.fault(), Some(Fault::OverCurrent));
        interrupt.run(600_000, Some(GOOD));
        assert!(!interrupt.request(true));
        interrupt.guard.restore(interrupt.now_ms);
        interrupt.run(10_000, Some(GOOD));
        assert!(!interrupt.guard.relay_on());

        interrupt.guard.acknowledge();
        interrupt.run(10_000, Some(GOOD));
        assert!(!interrupt.guard.relay_on(), "acknowledging never closes");
        assert!(interrupt.request(true));
        assert!(interrupt.guard.relay_on());
    }

    #[test]
    fn an_exceeded_limit_is_a_stored_risk_except_under_voltage() {
        let mut interrupt = Interrupt::closed();
        interrupt.run(1_000, Some(OVERLOAD));
        assert!(interrupt.guard.at_risk());
        interrupt.run(50_000, Some(GOOD));
        assert!(interrupt.guard.at_risk());
        interrupt.run(20_000, Some(GOOD));
        assert!(!interrupt.guard.at_risk());

        interrupt.run(1_000, Some(LOW_VOLTAGE));
        assert!(!interrupt.guard.at_risk());
    }

    #[test]
    fn deadlines_survive_a_clock_wrap() {
        let mut interrupt = Interrupt::at(u32::MAX - 1_295);
        interrupt.guard.restore(interrupt.now_ms);
        for _ in 0..3 {
            interrupt.run(1_000, None);
            interrupt.guard.on_reading(interrupt.now_ms, GOOD);
        }
        interrupt.guard.tick(interrupt.now_ms);
        assert!(interrupt.guard.relay_on());
        interrupt.run(METER_SILENCE_MS, None);
        assert_eq!(interrupt.guard.fault(), Some(Fault::MeterSilent));
    }

    #[test]
    fn weeks_of_silence_never_look_fresh() {
        let mut guard = SafetyGuard::new(CONFIG, 0);
        let mut now_ms = 0u32;
        for _ in 0..200 {
            now_ms = now_ms.wrapping_add(50_000_000);
            guard.tick(now_ms);
            assert!(guard.meter_lost(now_ms));
        }
    }

    #[test]
    fn retained_marks_tell_a_reset_from_a_power_cycle() {
        assert_eq!(RetainedMark::startup_cause([0, 0]), StartupCause::PowerOn);

        let mut interrupt = Interrupt::closed();
        let mark =
            |guard: &SafetyGuard| RetainedMark::startup_cause(RetainedMark::of(guard).bytes());
        assert_eq!(
            mark(&interrupt.guard),
            StartupCause::WatchdogReset {
                fault: None,
                at_risk: false
            }
        );
        interrupt.run(1_000, Some(OVERLOAD));
        assert_eq!(
            mark(&interrupt.guard),
            StartupCause::WatchdogReset {
                fault: None,
                at_risk: true
            }
        );
        interrupt.run(6_000, Some(OVERLOAD));
        assert_eq!(
            mark(&interrupt.guard),
            StartupCause::WatchdogReset {
                fault: Some(Fault::OverCurrent),
                at_risk: false
            }
        );

        // Damaged marks are a fault, never a power-on.
        for bytes in [[0xFF, 0xFF], [0x80, 0x00], [0x00, 0x7F], [0x8F, 0x70]] {
            assert_eq!(
                RetainedMark::startup_cause(bytes),
                StartupCause::WatchdogReset {
                    fault: Some(Fault::StateUnreadable),
                    at_risk: false
                }
            );
        }
    }

    #[test]
    fn fault_codes_round_trip() {
        for code in 0..=9 {
            assert_eq!(Fault::code(Fault::from_code(code).unwrap()), code);
        }
        assert_eq!(Fault::from_code(10), Err(UnknownFault));
    }
}
