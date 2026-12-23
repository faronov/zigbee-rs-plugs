//! The main loop's side of the meter.

use zigbee_plug_core::ElectricalSample;

/// Values for the Zigbee clusters and the lifetime energy.
///
/// Protection does not use this: the control interrupt gives its readings to
/// the safety guard directly.
pub trait MeterService {
    fn restore_energy_uwh(&mut self, total_uwh: u64);

    fn total_energy_uwh(&self) -> u64;

    /// The newest reading since the last call.
    fn take_sample(&mut self) -> Option<ElectricalSample>;
}
