//! Development-only fixed meter used until BRD4181A IADC wiring is proven.

use plug_router_app::MeterService;
use zigbee_plug_core::{ElectricalSample, Reading};

pub const READING_INTERVAL_MS: u32 = 1_000;
pub const DEVELOPMENT_ONLY: bool = true;

/// Synthetic zero load; never substitute this for calibrated data.
pub const READING: Reading = Reading {
    voltage_mv: 230_000,
    current_ma: 0,
    active_power_mw: 0,
    suspect: false,
};

/// Reports [`READING`] to the clusters once per start.
pub struct DevelopmentFixedMeter {
    total_energy_uwh: u64,
    emitted: bool,
}

impl DevelopmentFixedMeter {
    pub const fn new() -> Self {
        Self {
            total_energy_uwh: 0,
            emitted: false,
        }
    }
}

impl Default for DevelopmentFixedMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl MeterService for DevelopmentFixedMeter {
    fn restore_energy_uwh(&mut self, total_uwh: u64) {
        self.total_energy_uwh = total_uwh;
    }

    fn total_energy_uwh(&self) -> u64 {
        self.total_energy_uwh
    }

    fn take_sample(&mut self) -> Option<ElectricalSample> {
        if core::mem::replace(&mut self.emitted, true) {
            return None;
        }
        Some(ElectricalSample {
            voltage_mv: READING.voltage_mv,
            current_ma: READING.current_ma,
            active_power_mw: READING.active_power_mw,
            frequency_millihz: Some(50_000),
            total_energy_uwh: self.total_energy_uwh,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zigbee_plug_core::ProtectionConfig;

    #[test]
    fn fixed_meter_is_labeled_and_never_invents_energy() {
        assert!(core::hint::black_box(DEVELOPMENT_ONLY));
        assert_eq!(ProtectionConfig::DEFAULT.violation(READING), None);
        let mut meter = DevelopmentFixedMeter::new();
        meter.restore_energy_uwh(123_456);
        let sample = meter.take_sample().unwrap();
        assert_eq!(sample.total_energy_uwh, 123_456);
        assert_eq!((sample.current_ma, sample.active_power_mw), (0, 0));
        assert_eq!(meter.take_sample(), None);
    }
}
