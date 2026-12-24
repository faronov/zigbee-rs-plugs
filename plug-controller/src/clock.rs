//! The time and the period of the control interrupt.

use zigbee_plug_core::TickMillis;

/// Two hardware timers. An implementation only passes each call on; everything
/// that can be wrong lies above it, where a host test sees it.
///
/// A timer counts up and **starts over at zero when it reaches its capture
/// value**. So the one that makes the period cannot tell the time.
pub trait ControlTimers {
    const TICKS_PER_MS: u32;

    /// The clock: a timer whose capture value is the highest possible.
    fn clock_ticks(&self) -> u32;
    /// Start the period timer at zero, with the highest possible capture value.
    fn start_period_timer(&mut self);
    fn set_period_capture(&mut self, ticks: u32);
    /// Whether the period timer has reached its capture value since the last call.
    fn take_period(&mut self) -> bool;
}

/// Milliseconds for the interrupt and the main loop.
///
/// The clock wraps after some minutes (179 s on TLSR8258). [`now_ms`] has to be
/// called more often than that; the interrupt does it every period.
///
/// [`now_ms`]: Self::now_ms
pub struct ControlClock<T> {
    timers: T,
    millis: TickMillis,
}

impl<T: ControlTimers> ControlClock<T> {
    /// `None` if the timers have no tick rate.
    pub fn new(timers: T) -> Option<Self> {
        let millis = TickMillis::new(T::TICKS_PER_MS, timers.clock_ticks())?;
        Some(Self { timers, millis })
    }

    /// From now on a period ends every `period_ms`.
    ///
    /// The capture value follows the start at once. A timer that has passed it
    /// already would first run through all its bits.
    pub fn start(&mut self, period_ms: u32) {
        self.timers.start_period_timer();
        self.timers.set_period_capture(period_ms * T::TICKS_PER_MS);
    }

    pub fn now_ms(&mut self) -> u32 {
        self.millis.update(self.timers.clock_ticks())
    }
}
