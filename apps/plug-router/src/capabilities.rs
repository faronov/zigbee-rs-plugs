//! Platform capabilities used by the shared plug application.

use embedded_storage::nor_flash::NorFlash;
use zigbee_plug_controller::ControlService;

/// The platform's control interrupt and the outputs it drives.
pub trait LocalControl {
    /// Flash partition of the stored plug state.
    type Flash: NorFlash;

    /// Use the control service with its interrupt masked. The closure gets the
    /// interrupt's own millisecond clock.
    ///
    /// If the service wants the relay open afterwards, the platform opens it
    /// and calls [`ControlService::secure`] before returning. A closed relay
    /// may wait for the next interrupt.
    ///
    /// The interrupt itself calls [`ControlService::note_meter`] whenever a
    /// request to the meter goes out or its answer is in.
    fn with_control<R>(&mut self, f: impl FnOnce(&mut ControlService<Self::Flash>, u32) -> R) -> R;
}

/// Wrapping millisecond clock used for the 100 ms OnOff tick.
pub trait PlugClock {
    fn now_ms(&mut self) -> u32;
}
