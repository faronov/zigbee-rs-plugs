//! The main loop's clock.

use plug_router_app::PlugClock;
use zigbee_plug_core::TickMillis;

pub struct TlsrClock {
    ticks: TickMillis,
}

impl TlsrClock {
    pub fn new() -> Self {
        Self {
            ticks: TickMillis::new(
                tlsr8258_hal::timer::TICKS_PER_MS,
                tlsr8258_hal::timer::now_ticks(),
            )
            .expect("Timer0 has a nonzero tick rate"),
        }
    }
}

impl PlugClock for TlsrClock {
    fn now_ms(&mut self) -> u32 {
        self.ticks.update(tlsr8258_hal::timer::now_ticks())
    }
}
