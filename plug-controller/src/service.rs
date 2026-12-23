//! Everything a platform's 10 ms control interrupt does, without the hardware.
//!
//! The interrupt feeds meter readings into [`ControlService::guard_mut`] and
//! calls [`ControlService::tick`], then drives the returned [`Outputs`]. The
//! main loop uses the same object with the interrupt masked. Relay, button,
//! LED, protection and watchdog therefore work during any Zigbee operation.

use zigbee_plug_core::{Fault, ProtectionConfig, SafetyGuard};

use crate::button::{ButtonAction, ButtonGesture, button_action};
use crate::indicator::{NetworkStatus, status_led_on};
use crate::liveness::MainLoopHeartbeat;

pub const BUTTON_DEBOUNCE_MS: u32 = 30;
/// Hold time for pairing or a factory reset.
pub const FACTORY_RESET_HOLD_MS: u32 = 4_000;

/// Levels to drive after a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outputs {
    pub relay_on: bool,
    pub led_on: bool,
    pub feed_watchdog: bool,
}

pub struct ControlService {
    guard: SafetyGuard,
    gesture: ButtonGesture,
    heartbeat: MainLoopHeartbeat,
    network: NetworkStatus,
    /// The relay wish as the OnOff attribute knows it. A button press, a fault
    /// or a dropped On makes the guard's differ until the next exchange.
    attribute_on: bool,
    reset_requested: bool,
    /// From the long press until the reset is stored: the relay stays open.
    reset_hold: bool,
}

impl ControlService {
    pub const fn new(protection: ProtectionConfig, now_ms: u32) -> Self {
        Self {
            guard: SafetyGuard::new(protection, now_ms),
            gesture: ButtonGesture::new(BUTTON_DEBOUNCE_MS, FACTORY_RESET_HOLD_MS),
            heartbeat: MainLoopHeartbeat::new(now_ms),
            network: NetworkStatus::Offline,
            attribute_on: false,
            reset_requested: false,
            reset_hold: false,
        }
    }

    pub const fn guard(&self) -> &SafetyGuard {
        &self.guard
    }

    /// For the meter's readings.
    pub const fn guard_mut(&mut self) -> &mut SafetyGuard {
        &mut self.guard
    }

    /// One interrupt: deadlines, button, LED, watchdog, in that order.
    pub fn tick(&mut self, now_ms: u32, button_pressed: bool) -> Outputs {
        self.guard.tick(now_ms);

        if let Some(gesture) = self.gesture.sample(now_ms, button_pressed) {
            match button_action(gesture, self.guard.fault().is_some()) {
                ButtonAction::ClearTrip => self.guard.acknowledge(),
                ButtonAction::ToggleRelay if self.reset_hold => {}
                ButtonAction::ToggleRelay => {
                    self.guard.request(now_ms, !self.guard.wants_on());
                }
                ButtonAction::FactoryReset => {
                    self.hold_for_reset();
                    self.reset_requested = true;
                    self.network = NetworkStatus::Searching;
                }
            }
        }

        let relay_on = self.guard.relay_on();
        let shown = if self.guard.fault().is_some() || self.guard.meter_lost(now_ms) {
            NetworkStatus::Fault
        } else {
            self.network
        };
        Outputs {
            relay_on,
            led_on: status_led_on(shown, relay_on, now_ms),
            // Only here: after the protection deadlines were enforced. With
            // the relay closed the guard has seen a plausible reading within
            // its silence limit, or it has just opened the relay.
            feed_watchdog: self.heartbeat.may_feed(now_ms, relay_on),
        }
    }

    /// Exchange the relay wish with the OnOff attribute.
    ///
    /// `network` is a change the attribute saw since the last call. Returns
    /// the value the attribute must take, if it differs: a local change wins,
    /// and an On the guard refuses becomes Off.
    pub fn exchange_relay(&mut self, now_ms: u32, network: Option<bool>) -> Option<bool> {
        if self.attribute_on == self.guard.wants_on() {
            let on = network?;
            if !(on && self.reset_hold) {
                self.guard.request(now_ms, on);
            }
            self.attribute_on = self.guard.wants_on();
            return (self.attribute_on != on).then_some(self.attribute_on);
        }
        self.attribute_on = self.guard.wants_on();
        Some(self.attribute_on)
    }

    /// Apply the state of the last life: a fault, or the relay state to
    /// return to once the meter allows it. The attribute already has it.
    pub const fn restore(&mut self, now_ms: u32, relay_on: bool, fault: Option<Fault>) {
        match fault {
            Some(fault) => self.guard.latch(fault),
            None if relay_on => self.guard.restore(now_ms),
            None => {}
        }
        self.attribute_on = self.guard.wants_on();
    }

    pub const fn set_network_status(&mut self, status: NetworkStatus) {
        self.network = status;
    }

    /// The main loop completed a pass.
    pub const fn note_main_loop(&mut self, now_ms: u32) {
        self.heartbeat.note(now_ms);
    }

    /// Open the relay and refuse every On until [`Self::finish_reset`].
    pub fn hold_for_reset(&mut self) {
        self.guard.request(0, false);
        self.reset_hold = true;
    }

    pub const fn take_reset_request(&mut self) -> bool {
        core::mem::replace(&mut self.reset_requested, false)
    }

    pub const fn finish_reset(&mut self) {
        self.reset_hold = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zigbee_plug_core::{METER_SILENCE_MS, Reading};

    const GOOD: Reading = Reading {
        voltage_mv: 230_000,
        current_ma: 100,
        active_power_mw: 20_000,
    };
    const OVERLOAD: Reading = Reading {
        current_ma: 20_000,
        ..GOOD
    };

    struct Interrupt {
        service: ControlService,
        now_ms: u32,
        reading: Option<Reading>,
        outputs: Outputs,
        main_loop: bool,
    }

    impl Interrupt {
        fn new() -> Self {
            Self {
                service: ControlService::new(ProtectionConfig::DEFAULT, 0),
                now_ms: 0,
                reading: Some(GOOD),
                outputs: Outputs {
                    relay_on: false,
                    led_on: false,
                    feed_watchdog: true,
                },
                main_loop: true,
            }
        }

        fn run(&mut self, duration_ms: u32, pressed: bool) {
            for _ in 0..duration_ms / 10 {
                self.now_ms += 10;
                if self.now_ms.is_multiple_of(1_000)
                    && let Some(reading) = self.reading
                {
                    self.service.guard_mut().on_reading(self.now_ms, reading);
                }
                if self.main_loop {
                    self.service.note_main_loop(self.now_ms);
                }
                self.outputs = self.service.tick(self.now_ms, pressed);
            }
        }

        fn short_press(&mut self) {
            self.run(100, true);
            self.run(100, false);
        }

        fn network(&mut self, on: bool) -> Option<bool> {
            self.service.exchange_relay(self.now_ms, Some(on))
        }
    }

    #[test]
    fn a_short_press_toggles_without_any_network() {
        let mut interrupt = Interrupt::new();
        interrupt
            .service
            .set_network_status(NetworkStatus::Searching);
        interrupt.main_loop = false;
        interrupt.run(4_000, false);
        interrupt.short_press();
        assert!(interrupt.outputs.relay_on);
        assert!(!interrupt.service.take_reset_request());
        interrupt.run(30_000, false);
        assert!(interrupt.outputs.relay_on, "a long scan leaves the load on");
        assert_eq!(interrupt.service.exchange_relay(0, None), Some(true));
        interrupt.short_press();
        assert!(!interrupt.outputs.relay_on);
        // A local change wins over a command that crossed it.
        assert_eq!(interrupt.network(true), Some(false));
        assert_eq!(interrupt.service.exchange_relay(0, None), None);
    }

    #[test]
    fn protection_trips_while_the_main_loop_is_blocked() {
        let mut interrupt = Interrupt::new();
        interrupt.run(4_000, false);
        assert_eq!(interrupt.network(true), None);
        interrupt.run(10, false);
        assert!(interrupt.outputs.relay_on);

        interrupt.main_loop = false;
        interrupt.reading = Some(OVERLOAD);
        interrupt.run(7_000, false);
        assert!(!interrupt.outputs.relay_on);
        assert_eq!(interrupt.service.guard().fault(), Some(Fault::OverCurrent));
        // The attribute follows, and a remote On does not get through.
        assert_eq!(interrupt.service.exchange_relay(0, None), Some(false));
        assert_eq!(interrupt.service.exchange_relay(0, None), None);
        assert_eq!(interrupt.network(true), Some(false));
    }

    #[test]
    fn only_a_short_press_acknowledges_a_fault() {
        let mut interrupt = Interrupt::new();
        interrupt
            .service
            .restore(0, true, Some(Fault::RepeatedResets));
        interrupt.run(20_000, false);
        assert!(!interrupt.outputs.relay_on);
        assert!(interrupt.outputs.led_on, "the fault is shown");

        interrupt.run(5_000, true);
        interrupt.run(100, false);
        assert!(interrupt.service.take_reset_request());
        interrupt.service.finish_reset();
        assert_eq!(
            interrupt.service.guard().fault(),
            Some(Fault::RepeatedResets),
            "a factory reset does not clear it"
        );

        interrupt.short_press();
        assert_eq!(interrupt.service.guard().fault(), None);
        assert!(!interrupt.outputs.relay_on);
        interrupt.run(4_000, false);
        interrupt.short_press();
        assert!(interrupt.outputs.relay_on);
    }

    #[test]
    fn a_long_press_opens_the_relay_and_holds_it_until_the_reset_is_done() {
        let mut interrupt = Interrupt::new();
        interrupt.run(4_000, false);
        interrupt.network(true);
        interrupt.run(4_100, true);
        assert!(!interrupt.outputs.relay_on);
        assert!(interrupt.service.take_reset_request());
        assert!(!interrupt.service.take_reset_request());
        interrupt.run(100, false);
        interrupt.short_press();
        assert_eq!(interrupt.network(true), Some(false));
        assert_eq!(interrupt.network(true), Some(false));
        assert!(!interrupt.service.guard().wants_on());

        interrupt.service.finish_reset();
        assert_eq!(interrupt.network(true), None);
        interrupt.run(10, false);
        assert!(interrupt.outputs.relay_on);
    }

    #[test]
    fn a_dropped_or_refused_on_becomes_off_in_the_attribute() {
        let mut interrupt = Interrupt::new();
        interrupt.reading = None;
        assert_eq!(interrupt.network(true), None, "waits for the meter");
        interrupt.run(METER_SILENCE_MS, false);
        assert_eq!(interrupt.service.exchange_relay(0, None), Some(false));

        interrupt.reading = Some(OVERLOAD);
        interrupt.run(1_000, false);
        assert_eq!(interrupt.network(true), Some(false));
    }

    #[test]
    fn a_dead_meter_is_shown_even_with_the_relay_open() {
        let mut interrupt = Interrupt::new();
        interrupt.reading = None;
        interrupt.run(METER_SILENCE_MS - 10, false);
        assert!(!interrupt.outputs.led_on);
        interrupt.run(10, false);
        assert!(interrupt.outputs.led_on);
        assert!(interrupt.outputs.feed_watchdog, "restarting does not help");
    }
}
