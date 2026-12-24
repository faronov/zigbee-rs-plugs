//! Cross-platform smart-plug lifecycle over statically selected network roles.
//!
//! This crate owns the Zigbee side of a plug: the OnOff attribute and the
//! relay, meter values in the clusters, factory-reset ordering, and the 100 ms
//! On/Off tick. Relay, protection, button and stored state are
//! `zigbee_plug_controller::ControlService`, which the platform's interrupt
//! runs. Board GPIO, timers, meter acquisition, flash construction, and
//! product identity remain in the composition root.
//!
//! With the `router` feature, `PlugRouterApp` retains the child-capable parent
//! frontend used by the Telink products. [`AlwaysOnEndDevicePlugApp`] selects a conformant
//! receiver-on End Device for a MAC that cannot implement `ParentMacDriver`;
//! both wrappers own the same private plug behavior core.

#![no_std]

mod app;
mod capabilities;
#[cfg(feature = "green-power")]
mod green_power;
mod journal;
mod meter;
mod status;

#[cfg(feature = "router")]
pub use app::PlugRouterApp;
pub use app::{AlwaysOnEndDevicePlugApp, PlugRouterError, PlugStepOutcome};
pub use capabilities::{LocalControl, PlugClock};
#[cfg(feature = "green-power")]
pub use green_power::declare_green_power_endpoint;
pub use journal::{AllowedMoments, Prepared, SpareSector};
pub use meter::MeterService;
pub use status::{PlugStatus, network_status_for_router};
