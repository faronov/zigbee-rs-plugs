//! Platform capabilities used by the shared plug application.

use zigbee_plug_controller::ControlService;

/// The platform's control interrupt and the outputs it drives.
pub trait LocalControl {
    /// Use the control service with its interrupt masked. The closure gets the
    /// interrupt's own millisecond clock.
    ///
    /// If the service wants the relay open afterwards, the platform opens it
    /// before returning. A closed relay may wait for the next interrupt.
    fn with_control<R>(&mut self, f: impl FnOnce(&mut ControlService, u32) -> R) -> R;
}

/// Wrapping millisecond clock used for OnOff and checkpoint scheduling.
pub trait PlugClock {
    fn now_ms(&mut self) -> u32;
}
