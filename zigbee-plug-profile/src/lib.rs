//! Mapping from plug measurements to standard Zigbee clusters.

#![no_std]

use zigbee_mac::MacDriver;
use zigbee_plug_core::ElectricalSample;
use zigbee_runtime::ZigbeeDevice;
use zigbee_runtime::builder::EndpointBuilder;
use zigbee_runtime::profile::{
    ApplicationClusters, DeviceProfile, ExpectedReportClusters, ProfileComponent, ProfileError,
    SmartPlug, SmartPlugReporting,
};
use zigbee_runtime::role::DeviceRole;
use zigbee_zcl::clusters::Cluster;
use zigbee_zcl::clusters::electrical::AcScaling;
use zigbee_zcl::clusters::metering::UNIT_KWH;
use zigbee_zcl::clusters::on_off::{
    ATTR_ON_TIME, ATTR_START_UP_ON_OFF, CMD_OFF, CMD_ON, CMD_TOGGLE,
};
use zigbee_zcl::data_types::ZclValue;
use zigbee_zcl::{AttributeId, DeviceId, ZclStatus};

pub const HOME_AUTOMATION_PROFILE_ID: u16 = 0x0104;

pub struct ZigbeePlug {
    inner: SmartPlug,
}

impl ZigbeePlug {
    pub fn new(reporting: SmartPlugReporting) -> Result<Self, ZclStatus> {
        let mut inner = SmartPlug::new(reporting).with_metering(UNIT_KWH, 1, 1_000);
        inner.set_electrical_scaling(AcScaling {
            voltage_multiplier: 1,
            voltage_divisor: 10,
            current_multiplier: 1,
            current_divisor: 1_000,
            power_multiplier: 1,
            power_divisor: 1,
        })?;
        Ok(Self { inner })
    }

    pub fn into_device_profile(self, endpoint: u8) -> DeviceProfile<Self> {
        DeviceProfile::new(
            endpoint,
            HOME_AUTOMATION_PROFILE_ID,
            DeviceId::MAINS_POWER_OUTLET,
            self,
        )
    }

    pub fn update_sample(&mut self, sample: ElectricalSample) {
        let voltage_decivolts =
            ((u64::from(sample.voltage_mv) + 50) / 100).min(u64::from(u16::MAX)) as u16;
        let current_milliamps = sample.current_ma.min(u32::from(u16::MAX)) as u16;
        let power_watts = milliwatts_to_watts(sample.active_power_mw);

        self.inner
            .update_electrical(zigbee_runtime::profile::ElectricalReading {
                rms_voltage: voltage_decivolts,
                rms_current: current_milliamps,
                active_power_watts: power_watts,
            });
        self.inner
            .set_instantaneous_demand_watts(i32::from(power_watts));
        self.inner
            .restore_energy_delivered_wh(sample.total_energy_wh());
    }

    pub fn is_on(&self) -> bool {
        self.inner.is_on()
    }

    /// Invoke the On/Off cluster's own Toggle command locally, exactly as a
    /// network client's ZCL Toggle command would (see
    /// [`zigbee_zcl::clusters::on_off::CMD_TOGGLE`]). Used by a local
    /// button press so the physical control and a remote ZHA client always
    /// observe the same command semantics.
    pub fn local_toggle(&mut self) {
        let _ = self.inner.on_off_mut().handle_command(CMD_TOGGLE, &[]);
    }

    /// Force the On/Off attribute directly, as the cluster's own On/Off
    /// command would, without waiting for a network frame.
    ///
    /// The application uses it to keep the attribute equal to the relay: after
    /// a button press, and when the safety guard refuses or ends an On.
    pub fn local_set_on(&mut self, on: bool) {
        let command = if on { CMD_ON } else { CMD_OFF };
        let _ = self.inner.on_off_mut().handle_command(command, &[]);
    }

    pub fn tick_on_off(&mut self) {
        self.inner.tick_on_off();
    }

    pub fn tick_on_off_by(&mut self, elapsed_deciseconds: u32) {
        self.inner.tick_on_off_by(elapsed_deciseconds);
    }

    /// `StartUpOnOff` as a client reads and writes it.
    pub fn start_up(&self) -> u8 {
        match self.on_off_attribute(ATTR_START_UP_ON_OFF) {
            Some(ZclValue::Enum8(value)) => *value,
            // The cluster always has it.
            _ => 0,
        }
    }

    pub fn set_start_up(&mut self, value: u8) {
        let _ = self
            .inner
            .on_off_mut()
            .attributes_mut()
            .set_raw(ATTR_START_UP_ON_OFF, ZclValue::Enum8(value));
    }

    /// Time left of an On with a time limit, `None` without one.
    pub fn on_time_ms(&self) -> Option<u32> {
        match self.on_off_attribute(ATTR_ON_TIME) {
            Some(ZclValue::U16(tenths)) if self.is_on() && *tenths != 0 => {
                Some(u32::from(*tenths) * 100)
            }
            _ => None,
        }
    }

    fn on_off_attribute(&self, id: AttributeId) -> Option<&ZclValue> {
        self.inner.on_off().attributes().get(id)
    }

    pub const fn inner(&self) -> &SmartPlug {
        &self.inner
    }

    pub fn inner_mut(&mut self) -> &mut SmartPlug {
        &mut self.inner
    }
}

impl ProfileComponent for ZigbeePlug {
    fn configure_endpoint(&self, endpoint: EndpointBuilder) -> EndpointBuilder {
        self.inner.configure_endpoint(endpoint)
    }

    fn collect_clusters<'a>(
        &'a mut self,
        endpoint: u8,
        clusters: &mut ApplicationClusters<'a>,
    ) -> Result<(), ProfileError> {
        self.inner.collect_clusters(endpoint, clusters)
    }

    fn expected_report_cluster_ids(&self, out: &mut ExpectedReportClusters) {
        self.inner.expected_report_cluster_ids(out);
    }

    fn expected_report_clusters(&self) -> usize {
        self.inner.expected_report_clusters()
    }

    // `ZigbeeDevice` is now generic over its logical role `R` (see
    // `zigbee_runtime::role`); a smart-plug image builds a `Router`, but this
    // adapter stays role-generic so the same profile can also be reported
    // through an end-device or relay device in host tests. The forwarded
    // `SmartPlug::configure_default_reporting` has the identical `<M, R>`
    // bound upstream.
    fn configure_default_reporting<M: MacDriver, R: DeviceRole>(
        &self,
        endpoint: u8,
        device: &mut ZigbeeDevice<M, R>,
    ) -> Result<(), ProfileError> {
        self.inner.configure_default_reporting(endpoint, device)
    }
}

fn milliwatts_to_watts(milliwatts: i32) -> i16 {
    let rounded = if milliwatts >= 0 {
        milliwatts.saturating_add(500) / 1_000
    } else {
        milliwatts.saturating_sub(500) / 1_000
    };
    rounded.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;
    use zigbee_zcl::ClusterId;
    use zigbee_zcl::clusters::electrical::{
        ATTR_AC_CURRENT_DIVISOR, ATTR_ACTIVE_POWER, ATTR_RMS_CURRENT, ATTR_RMS_VOLTAGE,
    };
    use zigbee_zcl::clusters::on_off::CMD_ON_WITH_TIMED_OFF;

    #[test]
    fn the_start_up_setting_is_the_standard_attribute() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default()).unwrap();
        assert_eq!(profile.start_up(), 0xFF, "previous");
        let on_off = profile.inner_mut().on_off_mut();
        // As a Write Attributes command does it.
        let mut write = |value| {
            on_off
                .attributes_mut()
                .set(ATTR_START_UP_ON_OFF, ZclValue::Enum8(value))
        };
        assert_eq!(write(0x03), Err(ZclStatus::InvalidValue));
        assert_eq!(write(0x02), Ok(()));
        assert_eq!(profile.start_up(), 0x02);
        profile.set_start_up(0x00);
        assert_eq!(profile.start_up(), 0x00);
        let definition = *profile
            .inner()
            .on_off()
            .attributes()
            .find(ATTR_START_UP_ON_OFF)
            .unwrap();
        assert!(definition.access.is_readable() && definition.access.is_writable());
    }

    #[test]
    fn a_timed_on_has_a_remaining_time_and_a_plain_one_has_none() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default()).unwrap();
        profile.local_set_on(true);
        assert_eq!(profile.on_time_ms(), None);
        profile
            .inner_mut()
            .on_off_mut()
            .handle_command(CMD_ON_WITH_TIMED_OFF, &[0, 50, 0, 0, 0])
            .unwrap();
        assert_eq!(profile.on_time_ms(), Some(5_000));
        profile.tick_on_off_by(20);
        assert_eq!(profile.on_time_ms(), Some(3_000));
        profile.local_set_on(false);
        assert_eq!(profile.on_time_ms(), None);
    }

    #[test]
    fn sample_uses_zha_friendly_scaling() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default()).unwrap();
        profile.update_sample(ElectricalSample {
            voltage_mv: 230_040,
            current_ma: 1_234,
            active_power_mw: 282_600,
            frequency_millihz: Some(50_000),
            total_energy_uwh: 12_345_678_000,
        });

        let electrical = profile.inner().electrical().attributes();
        assert_eq!(
            electrical.get(ATTR_RMS_VOLTAGE),
            Some(&ZclValue::U16(2_300))
        );
        assert_eq!(
            electrical.get(ATTR_RMS_CURRENT),
            Some(&ZclValue::U16(1_234))
        );
        assert_eq!(electrical.get(ATTR_ACTIVE_POWER), Some(&ZclValue::I16(283)));
        assert_eq!(
            electrical.get(ATTR_AC_CURRENT_DIVISOR),
            Some(&ZclValue::U16(1_000))
        );
        assert_eq!(profile.inner().total_energy_delivered_wh(), Some(12_345));
    }

    #[test]
    fn negative_power_rounds_away_from_zero() {
        assert_eq!(milliwatts_to_watts(-1_500), -2);
        assert_eq!(milliwatts_to_watts(1_500), 2);
    }

    #[test]
    fn local_toggle_matches_a_network_toggle_command() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default()).unwrap();
        assert!(!profile.is_on());
        profile.local_toggle();
        assert!(profile.is_on());
        profile.local_toggle();
        assert!(!profile.is_on());
    }

    #[test]
    fn local_set_on_forces_the_attribute_regardless_of_current_state() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default()).unwrap();
        profile.local_set_on(true);
        assert!(profile.is_on());
        profile.local_set_on(true);
        assert!(profile.is_on());
        profile.local_set_on(false);
        assert!(!profile.is_on());
    }

    #[test]
    fn interview_completion_uses_the_smart_plug_report_clusters() {
        let profile = ZigbeePlug::new(SmartPlugReporting::default()).unwrap();
        let mut expected = ExpectedReportClusters::new();
        profile.expected_report_cluster_ids(&mut expected);
        assert_eq!(
            expected.as_slice(),
            &[
                ClusterId::ON_OFF.0,
                ClusterId::ELECTRICAL_MEASUREMENT.0,
                ClusterId::METERING.0,
            ]
        );
    }
}
