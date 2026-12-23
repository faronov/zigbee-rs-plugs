//! Everything a platform's 10 ms control interrupt does, without the hardware.
//!
//! In every interrupt the platform
//!
//! 1. gives new meter readings to [`ControlService::guard_mut`],
//! 2. calls [`ControlService::tick`] and drives the returned [`Outputs`],
//! 3. calls [`ControlService::secure`], which makes a trip, an overload or a
//!    changed relay durable.
//!
//! The stored state always stops allowing a restart *before* the relay closes,
//! and allows one again only after [`zigbee_plug_core::SETTLED_MS`] of healthy
//! running.
//!
//! The main loop uses the same object with the interrupt masked. Relay,
//! button, LED, protection and watchdog therefore work during any Zigbee
//! operation, and so does the memory of why the relay is open.

use embedded_storage::nor_flash::NorFlash;
use zigbee_plug_core::{Fault, ProtectionConfig, SafetyGuard, StartupCause};

use crate::button::{ButtonAction, ButtonGesture, button_action};
use crate::indicator::{NetworkStatus, status_led_on};
use crate::liveness::MainLoopHeartbeat;
use crate::state_log::{PlugState, StartUp, StateLog, StorageError, StoredRelay};

pub const BUTTON_DEBOUNCE_MS: u32 = 30;
/// Hold time for pairing or a factory reset.
pub const FACTORY_RESET_HOLD_MS: u32 = 4_000;

/// Watchdog resets, without [`HEALTHY_RUNNING_MS`] in between, after which the
/// relay stays off.
pub const MAX_WATCHDOG_RESETS: u8 = 3;
/// Running time with a working meter, no exceeded limit and no fault that
/// forgives earlier watchdog resets.
pub const HEALTHY_RUNNING_MS: u32 = 3_600_000;
/// Interval between two records that only bring the energy up to date.
pub const ENERGY_INTERVAL_MS: u32 = 60_000;
/// Shortest time between two records for an ordinary change. Faults and
/// everything else that keeps the relay open do not wait for it.
pub const ORDINARY_INTERVAL_MS: u32 = 10_000;
/// How long the interrupt may fail to write an inhibit before the relay opens.
/// The flash can be busy with the main loop for a moment.
const SECURE_RETRY_MS: u32 = 500;

/// Levels to drive after a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outputs {
    pub relay_on: bool,
    pub led_on: bool,
    pub feed_watchdog: bool,
    /// What the retained mark must say: the relay is closed for no limited
    /// time, and nothing is wrong. See `zigbee_plug_core::RetainedMark`.
    pub clean: bool,
}

/// What the main loop knows that the interrupt does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MainLoopState {
    pub start_up: StartUp,
    pub energy_uwh: u64,
}

pub struct ControlService<F> {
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
    /// From an error that ends the application until the restart.
    shutting_down: bool,
    /// End of an On with a time limit.
    off_at_ms: Option<u32>,
    log: StateLog<F>,
    watchdog_resets: u8,
    stored_ms: u32,
    /// Since when an inhibit waits to be written.
    unsecured_ms: Option<u32>,
}

impl<F: NorFlash> ControlService<F> {
    /// Read the stored state and decide how to start. The relay is open, and
    /// closes only on the meter's readings.
    ///
    /// A watchdog reset and every fault are stored here, before anything that
    /// can hang.
    pub fn start(
        protection: ProtectionConfig,
        flash: F,
        cause: StartupCause,
        now_ms: u32,
    ) -> Result<Self, StorageError> {
        let mut log = StateLog::open(flash)?;
        let mut state = *log.state();
        let permitted = match cause {
            StartupCause::PowerOn => true,
            StartupCause::Reset { was_clean } => {
                state.watchdog_resets = state.watchdog_resets.saturating_add(1);
                let permitted = was_clean && state.relay == StoredRelay::Closed;
                if !permitted {
                    state.relay = StoredRelay::Unsettled;
                }
                permitted
            }
        };
        if state.watchdog_resets >= MAX_WATCHDOG_RESETS {
            state.fault.get_or_insert(Fault::RepeatedResets);
        }

        let mut guard = SafetyGuard::new(protection, now_ms);
        match state.fault {
            Some(fault) => guard.latch(fault),
            None if permitted && state.restores() => guard.restore(now_ms),
            None => {}
        }
        if (state != *log.state() || !log.is_written()) && log.store(state).is_err() {
            // The interrupt keeps trying to store this.
            guard.latch(Fault::Storage);
        }
        Ok(Self {
            attribute_on: guard.wants_on(),
            guard,
            gesture: ButtonGesture::new(BUTTON_DEBOUNCE_MS, FACTORY_RESET_HOLD_MS),
            heartbeat: MainLoopHeartbeat::new(now_ms),
            network: NetworkStatus::Offline,
            reset_requested: false,
            reset_hold: false,
            shutting_down: false,
            off_at_ms: None,
            watchdog_resets: state.watchdog_resets,
            log,
            stored_ms: now_ms.wrapping_sub(ORDINARY_INTERVAL_MS),
            unsecured_ms: None,
        })
    }

    pub const fn guard(&self) -> &SafetyGuard {
        &self.guard
    }

    /// For the meter's readings.
    pub const fn guard_mut(&mut self) -> &mut SafetyGuard {
        &mut self.guard
    }

    pub const fn stored(&self) -> &PlugState {
        self.log.state()
    }

    /// One interrupt: deadlines, button, relay, LED, watchdog, in that order.
    pub fn tick(&mut self, now_ms: u32, button_pressed: bool) -> Outputs {
        self.guard.tick(now_ms);
        if let Some(off_at_ms) = self.off_at_ms
            && now_ms.wrapping_sub(off_at_ms) <= i32::MAX as u32
        {
            self.switch(now_ms, false);
        }

        if let Some(gesture) = self.gesture.sample(now_ms, button_pressed) {
            match button_action(gesture, self.guard.fault().is_some()) {
                ButtonAction::ClearTrip => self.guard.acknowledge(),
                ButtonAction::ToggleRelay => self.switch(now_ms, !self.guard.wants_on()),
                ButtonAction::FactoryReset => {
                    self.hold_for_reset();
                    self.reset_requested = true;
                    self.network = NetworkStatus::Searching;
                }
            }
        }

        // `secure` prepared this in an earlier interrupt.
        if self.log.state().relay == StoredRelay::Unsettled {
            self.guard.close_now(now_ms);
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
            clean: self.guard.is_clean(now_ms) && self.off_at_ms.is_none(),
        }
    }

    /// Withdraw from flash what is no longer true, after the relay was driven,
    /// and what will not be true once the relay closes in the next interrupt.
    ///
    /// Costs one short program operation, and only when something changed.
    pub fn secure(&mut self, now_ms: u32) {
        // First: an append that could not be verified may have changed what a
        // restart would find.
        let result = self
            .log
            .read_back()
            .and_then(|()| match self.guard.inhibit() {
                Some(fault) => self.log.inhibit(fault),
                None if self.stored_relay_holds() => Ok(()),
                None => self.log.withdraw_relay(),
            });
        match result {
            Ok(()) => self.unsecured_ms = None,
            Err(StorageError) => {
                let since_ms = *self.unsecured_ms.get_or_insert(now_ms);
                if now_ms.wrapping_sub(since_ms) >= SECURE_RETRY_MS {
                    self.guard.latch(Fault::Storage);
                }
            }
        }
    }

    /// Whether the last [`secure`](Self::secure) succeeded: the flash holds
    /// nothing that would wrongly close the relay after a restart.
    pub const fn is_secured(&self) -> bool {
        self.unsecured_ms.is_none()
    }

    /// Whether a power cut now may find the relay state that is stored.
    fn stored_relay_holds(&self) -> bool {
        match self.log.state().relay {
            StoredRelay::Unsettled => true,
            _ if self.shutting_down || self.guard.is_ready_to_close() => false,
            StoredRelay::Open => !self.guard.relay_on(),
            StoredRelay::Closed => self.guard.keeps_on() && self.off_at_ms.is_none(),
        }
    }

    /// The main loop's turn to store: a new record for every change, or for
    /// the energy. `at_once` ignores the interval between ordinary changes.
    ///
    /// Only a change that lets a restart close the relay waits for that
    /// interval. One that forbids it is stored now, for example the setting
    /// "off".
    ///
    /// Returns whether a record was written. A failure is fatal for the caller,
    /// so it opens the relay, and [`secure`](Self::secure) withdraws whatever
    /// the failed append left behind.
    pub fn store(
        &mut self,
        now_ms: u32,
        main_loop: MainLoopState,
        at_once: bool,
    ) -> Result<bool, StorageError> {
        let stored = *self.log.state();
        let fault = self.guard.inhibit();
        // Other faults are no reason to forget how often the plug hung.
        let resets_acknowledged =
            stored.fault == Some(Fault::RepeatedResets) && self.guard.fault().is_none();
        if resets_acknowledged || self.guard.healthy_ms(now_ms) >= HEALTHY_RUNNING_MS {
            self.watchdog_resets = 0;
        }
        let relay = if !self.guard.wants_on() {
            StoredRelay::Open
        } else if self.off_at_ms.is_none() && self.guard.is_settled(now_ms) {
            StoredRelay::Closed
        } else if self.stored_relay_holds() {
            stored.relay
        } else {
            StoredRelay::Unsettled
        };
        let state = PlugState {
            relay,
            fault,
            watchdog_resets: self.watchdog_resets,
            start_up: main_loop.start_up,
            energy_uwh: main_loop.energy_uwh,
        };

        let urgent = at_once
            || (fault.is_some() && fault != stored.fault)
            || (stored.restores() && !state.restores())
            || state.watchdog_resets != stored.watchdog_resets;
        let changed =
            relay != stored.relay || fault != stored.fault || state.start_up != stored.start_up;
        let age_ms = now_ms.wrapping_sub(self.stored_ms);
        if !(urgent || (changed && age_ms >= ORDINARY_INTERVAL_MS) || age_ms >= ENERGY_INTERVAL_MS)
        {
            return Ok(false);
        }
        if let Err(error) = self.log.store(state) {
            self.shut_down(now_ms);
            return Err(error);
        }
        self.stored_ms = now_ms;
        Ok(true)
    }

    /// Exchange the relay wish with the OnOff attribute.
    ///
    /// `network` is a change the attribute saw since the last call. Returns
    /// the value the attribute must take, if it differs: a local change wins,
    /// and an On the guard refuses becomes Off.
    pub fn exchange_relay(&mut self, now_ms: u32, network: Option<bool>) -> Option<bool> {
        if self.attribute_on == self.guard.wants_on() {
            let on = network?;
            self.switch(now_ms, on);
            self.attribute_on = self.guard.wants_on();
            return (self.attribute_on != on).then_some(self.attribute_on);
        }
        self.attribute_on = self.guard.wants_on();
        Some(self.attribute_on)
    }

    /// Time left of an On with a time limit (`OnTime`), `None` without one.
    ///
    /// The interrupt ends it, also while the main loop is blocked.
    pub const fn limit_on_time(&mut self, now_ms: u32, remaining_ms: Option<u32>) {
        self.off_at_ms = match remaining_ms {
            Some(remaining_ms) if self.guard.wants_on() => Some(now_ms.wrapping_add(remaining_ms)),
            _ => None,
        };
    }

    /// The plug ends with an error: open the relay for good. Nothing closes it
    /// any more, and [`secure`](Self::secure) withdraws the stored state
    /// whatever it says, because the setting may close the relay from any.
    ///
    /// The platform then waits for [`is_secured`](Self::is_secured) before it
    /// restarts.
    pub fn shut_down(&mut self, now_ms: u32) {
        self.switch(now_ms, false);
        self.shutting_down = true;
        self.unsecured_ms.get_or_insert(now_ms);
    }

    fn switch(&mut self, now_ms: u32, on: bool) {
        if on && (self.reset_hold || self.shutting_down) {
            return;
        }
        self.guard.request(now_ms, on);
        if !self.guard.wants_on() {
            self.off_at_ms = None;
        }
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
        self.switch(0, false);
        self.reset_hold = true;
    }

    pub const fn take_reset_request(&mut self) -> bool {
        core::mem::replace(&mut self.reset_requested, false)
    }

    pub const fn finish_reset(&mut self) {
        self.reset_hold = false;
    }
}
