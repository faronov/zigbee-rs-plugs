//! Host-testable local behavior of a smart plug: button, LED, relay
//! protection, stored state and watchdog policy.
//!
//! [`ControlService`] combines them. A platform runs it from its control
//! interrupt and lets the main loop use it with that interrupt masked; it owns
//! no pin and no clock. [`ControlClock`] is the time of both.

#![no_std]

pub mod button;
pub mod clock;
pub mod indicator;
pub mod liveness;
pub mod service;
pub mod spare;
pub mod state_log;

pub use button::{
    ButtonAction, ButtonDebouncer, ButtonEdge, ButtonGesture, ButtonGestureEvent, button_action,
};
pub use clock::{ControlClock, ControlTimers};
pub use indicator::{FlashStop, NetworkStatus, status_led_on};
pub use liveness::{MAX_SILENCE_RELAY_CLOSED_MS, MAX_SILENCE_RELAY_OPEN_MS, MainLoopHeartbeat};
pub use service::{
    BUTTON_DEBOUNCE_MS, ControlService, ENERGY_STEP_UWH, FACTORY_RESET_HOLD_MS, FlashWork,
    HEALTHY_RUNNING_MS, MAX_WATCHDOG_RESETS, MainLoopState, ORDINARY_INTERVAL_MS, Outputs, Search,
    Stored,
};
pub use spare::{Moments, Sectors};
pub use state_log::{PlugState, StartUp, StateLog, StorageError, StoredRelay};
