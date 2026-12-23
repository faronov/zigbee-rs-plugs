//! The BL0942 as the main loop sees it: cluster values and lifetime energy.
//!
//! The control interrupt owns the UART and judges every frame; this only
//! converts the newest accepted one. The calibration is the reference value of
//! the common 1 mOhm board, not a per-unit calibration: treat readings as
//! indicative until a unit was compared with a reference meter.

use bl0942::{EnergyTracker, Measurement};
use plug_router_app::MeterService;
use tlsr8258_hal::timer;
use tlsr8258_hal::uart::{Config, Parity, StopBits, Uart};
use zigbee_plug_core::ElectricalSample;

use crate::local_control::{self, CALIBRATION};
use crate::product::board::Bl0942Pins;

/// The board's metering UART, 4800 8N1.
pub fn metering_uart(pins: Bl0942Pins, uart: tlsr8258_hal::peripherals::Uart) -> Option<Uart> {
    let config = Config {
        tx: pins.tx,
        rx: pins.rx,
        baud_rate: 4_800,
        system_clock_hz: timer::TICKS_PER_MS * 1_000,
        parity: Parity::None,
        stop_bits: StopBits::One,
        rts: None,
        cts: None,
    };
    Uart::new(uart, config).ok()
}

pub struct Bl0942Meter {
    energy: EnergyTracker,
}

impl Bl0942Meter {
    pub fn new() -> Option<Self> {
        let energy = EnergyTracker::new(CALIBRATION.energy_counts_per_kwh()).ok()?;
        Some(Self { energy })
    }
}

impl MeterService for Bl0942Meter {
    fn restore_energy_uwh(&mut self, total_uwh: u64) {
        self.energy.restore_total_uwh(total_uwh);
    }

    fn total_energy_uwh(&self) -> u64 {
        self.energy.total_uwh()
    }

    fn take_sample(&mut self) -> Option<ElectricalSample> {
        let frame = local_control::take_frame()?;
        // The chip's counter wraps; only the tracker's total is monotonic.
        self.energy.observe(frame.energy_counter);
        let measurement = Measurement::from_raw(frame, CALIBRATION);
        Some(ElectricalSample {
            voltage_mv: measurement.voltage_mv,
            current_ma: measurement.current_ma,
            active_power_mw: measurement.active_power_mw,
            frequency_millihz: frame.frequency_millihz(),
            total_energy_uwh: self.energy.total_uwh(),
        })
    }
}
