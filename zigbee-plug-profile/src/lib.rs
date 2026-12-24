//! Mapping from plug measurements to standard Zigbee clusters.

#![no_std]

mod electrical;

pub use electrical::PlugElectrical;

use zigbee_mac::MacDriver;
use zigbee_plug_core::ElectricalSample;
use zigbee_runtime::builder::EndpointBuilder;
use zigbee_runtime::profile::{
    ApplicationClusters, DeviceProfile, ExpectedReportClusters, ProfileComponent, ProfileError,
    SmartPlugReporting,
};
use zigbee_runtime::role::DeviceRole;
use zigbee_runtime::{ClusterRef, ZigbeeDevice};
use zigbee_zcl::clusters::Cluster;
use zigbee_zcl::clusters::electrical::{ATTR_ACTIVE_POWER, ATTR_RMS_CURRENT, ATTR_RMS_VOLTAGE};
use zigbee_zcl::clusters::metering::{
    ATTR_CURRENT_SUMMATION_DELIVERED, ATTR_INSTANTANEOUS_DEMAND, MeteringCluster, UNIT_KWH,
};
use zigbee_zcl::clusters::on_off::{
    ATTR_ON_OFF, ATTR_ON_TIME, ATTR_START_UP_ON_OFF, CMD_OFF, CMD_ON, CMD_TOGGLE, OnOffCluster,
};
use zigbee_zcl::data_types::{ZclDataType, ZclValue};
use zigbee_zcl::foundation::reporting::{ReportDirection, ReportingConfig};
use zigbee_zcl::{AttributeId, ClusterId, DeviceId};

pub const HOME_AUTOMATION_PROFILE_ID: u16 = 0x0104;

/// On/Off, Electrical Measurement and Metering of one plug.
///
/// The core's `SmartPlug` archetype with [`PlugElectrical`] in place of the
/// core's Electrical Measurement cluster. Reporting is configured the same way.
pub struct ZigbeePlug {
    on_off: OnOffCluster,
    electrical: PlugElectrical,
    metering: MeteringCluster,
    reporting: SmartPlugReporting,
}

impl ZigbeePlug {
    pub fn new(reporting: SmartPlugReporting) -> Self {
        Self {
            on_off: OnOffCluster::new(),
            electrical: PlugElectrical::new(),
            metering: MeteringCluster::new(UNIT_KWH, 1, 1_000),
            reporting,
        }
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

        self.electrical
            .set_measurements(voltage_decivolts, current_milliamps, power_watts);
        self.metering
            .set_instantaneous_demand(i32::from(power_watts));
        self.metering.set_total_delivered(sample.total_energy_wh());
    }

    pub fn is_on(&self) -> bool {
        self.on_off.is_on()
    }

    /// Invoke the On/Off cluster's own Toggle command locally, exactly as a
    /// network client's ZCL Toggle command would (see
    /// [`zigbee_zcl::clusters::on_off::CMD_TOGGLE`]). Used by a local
    /// button press so the physical control and a remote ZHA client always
    /// observe the same command semantics.
    pub fn local_toggle(&mut self) {
        let _ = self.on_off.handle_command(CMD_TOGGLE, &[]);
    }

    /// Force the On/Off attribute directly, as the cluster's own On/Off
    /// command would, without waiting for a network frame.
    ///
    /// The application uses it to keep the attribute equal to the relay: after
    /// a button press, and when the safety guard refuses or ends an On.
    pub fn local_set_on(&mut self, on: bool) {
        let command = if on { CMD_ON } else { CMD_OFF };
        let _ = self.on_off.handle_command(command, &[]);
    }

    pub fn tick_on_off(&mut self) {
        self.on_off.tick();
    }

    pub fn tick_on_off_by(&mut self, elapsed_deciseconds: u32) {
        self.on_off.tick_by(elapsed_deciseconds);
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
            .on_off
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
        self.on_off.attributes().get(id)
    }

    pub fn on_off_mut(&mut self) -> &mut OnOffCluster {
        &mut self.on_off
    }

    pub const fn electrical(&self) -> &PlugElectrical {
        &self.electrical
    }

    pub fn total_energy_delivered_wh(&self) -> u64 {
        self.metering.get_total_delivered()
    }

    /// The default reports, equal to those of the core's `SmartPlug`.
    fn default_reports(&self) -> [(ClusterId, ReportingConfig); 6] {
        use ZclDataType::{Bool, I16, I32, U16, U48};
        let r = &self.reporting;
        let on_off = (0, r.on_off_max_secs);
        let voltage = (r.voltage_min_secs, r.voltage_max_secs);
        let current = (r.current_min_secs, r.current_max_secs);
        let power = (r.power_min_secs, r.power_max_secs);
        let energy = (r.energy_min_secs, r.energy_max_secs);
        let voltage_change = ZclValue::U16(r.voltage_change);
        let current_change = ZclValue::U16(r.current_change);
        let power_change = ZclValue::I16(r.power_change_watts);
        let demand_change = ZclValue::I32(r.demand_change_watts);
        const ELECTRICAL: ClusterId = ClusterId::ELECTRICAL_MEASUREMENT;
        const METERING: ClusterId = ClusterId::METERING;
        [
            // Bool has no threshold: every change is reported at once, and the
            // longest interval is only a heartbeat.
            (ClusterId::ON_OFF, report(ATTR_ON_OFF, Bool, on_off, None)),
            (
                ELECTRICAL,
                report(ATTR_RMS_VOLTAGE, U16, voltage, Some(voltage_change)),
            ),
            (
                ELECTRICAL,
                report(ATTR_RMS_CURRENT, U16, current, Some(current_change)),
            ),
            (
                ELECTRICAL,
                report(ATTR_ACTIVE_POWER, I16, power, Some(power_change)),
            ),
            (
                METERING,
                report(
                    ATTR_CURRENT_SUMMATION_DELIVERED,
                    U48,
                    energy,
                    Some(ZclValue::U48(1)),
                ),
            ),
            (
                METERING,
                report(ATTR_INSTANTANEOUS_DEMAND, I32, energy, Some(demand_change)),
            ),
        ]
    }
}

fn report(
    attribute_id: AttributeId,
    data_type: ZclDataType,
    (min_interval, max_interval): (u16, u16),
    reportable_change: Option<ZclValue>,
) -> ReportingConfig {
    ReportingConfig {
        direction: ReportDirection::Send,
        attribute_id,
        data_type,
        min_interval,
        max_interval,
        reportable_change,
    }
}

impl ProfileComponent for ZigbeePlug {
    fn configure_endpoint(&self, endpoint: EndpointBuilder) -> EndpointBuilder {
        endpoint
            .cluster_server(ClusterId::BASIC)
            .cluster_server(ClusterId::IDENTIFY)
            .cluster_server(ClusterId::ON_OFF)
            .cluster_server(ClusterId::ELECTRICAL_MEASUREMENT)
            .cluster_server(ClusterId::METERING)
    }

    fn collect_clusters<'a>(
        &'a mut self,
        endpoint: u8,
        clusters: &mut ApplicationClusters<'a>,
    ) -> Result<(), ProfileError> {
        let owned: [&mut dyn Cluster; 3] =
            [&mut self.on_off, &mut self.electrical, &mut self.metering];
        for cluster in owned {
            clusters
                .push(ClusterRef { endpoint, cluster })
                .map_err(|_| ProfileError::TooManyClusters)?;
        }
        Ok(())
    }

    fn expected_report_cluster_ids(&self, out: &mut ExpectedReportClusters) {
        for cluster in [
            ClusterId::ON_OFF,
            ClusterId::ELECTRICAL_MEASUREMENT,
            ClusterId::METERING,
        ] {
            let _ = out.push(cluster.0);
        }
    }

    fn configure_default_reporting<M: MacDriver, R: DeviceRole>(
        &self,
        endpoint: u8,
        device: &mut ZigbeeDevice<M, R>,
    ) -> Result<(), ProfileError> {
        for (cluster, config) in self.default_reports() {
            device
                .reporting_mut()
                .configure_for_cluster(endpoint, cluster.0, config)
                .map_err(ProfileError::Reporting)?;
        }
        Ok(())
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
    extern crate std;

    use super::*;
    use std::format;
    use std::string::String;
    use std::vec::Vec;
    use zigbee_mac::mock::MockMac;
    use zigbee_runtime::profile::{ApplicationProfile, SmartPlug};
    use zigbee_runtime::role::EndDevice;
    use zigbee_zcl::ZclStatus;
    use zigbee_zcl::clusters::electrical::ATTR_AC_CURRENT_DIVISOR;
    use zigbee_zcl::clusters::on_off::CMD_ON_WITH_TIMED_OFF;

    #[test]
    fn the_start_up_setting_is_the_standard_attribute() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default());
        assert_eq!(profile.start_up(), 0xFF, "previous");
        let on_off = profile.on_off_mut();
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
            .on_off
            .attributes()
            .find(ATTR_START_UP_ON_OFF)
            .unwrap();
        assert!(definition.access.is_readable() && definition.access.is_writable());
    }

    #[test]
    fn a_timed_on_has_a_remaining_time_and_a_plain_one_has_none() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default());
        profile.local_set_on(true);
        assert_eq!(profile.on_time_ms(), None);
        profile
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
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default());
        profile.update_sample(ElectricalSample {
            voltage_mv: 230_040,
            current_ma: 1_234,
            active_power_mw: 282_600,
            frequency_millihz: Some(50_000),
            total_energy_uwh: 12_345_678_000,
        });

        let electrical = profile.electrical().attributes();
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
        assert_eq!(profile.total_energy_delivered_wh(), 12_345);
    }

    #[test]
    fn negative_power_rounds_away_from_zero() {
        assert_eq!(milliwatts_to_watts(-1_500), -2);
        assert_eq!(milliwatts_to_watts(1_500), 2);
    }

    #[test]
    fn local_toggle_matches_a_network_toggle_command() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default());
        assert!(!profile.is_on());
        profile.local_toggle();
        assert!(profile.is_on());
        profile.local_toggle();
        assert!(!profile.is_on());
    }

    #[test]
    fn local_set_on_forces_the_attribute_regardless_of_current_state() {
        let mut profile = ZigbeePlug::new(SmartPlugReporting::default());
        profile.local_set_on(true);
        assert!(profile.is_on());
        profile.local_set_on(true);
        assert!(profile.is_on());
        profile.local_set_on(false);
        assert!(!profile.is_on());
    }

    #[test]
    fn interview_completion_uses_the_smart_plug_report_clusters() {
        let profile = ZigbeePlug::new(SmartPlugReporting::default());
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

    /// The plug replaces the core's archetype to save RAM; endpoint and default
    /// reporting must stay the same.
    #[test]
    fn endpoint_and_reporting_match_the_core_archetype() {
        fn describe(profile: &impl ApplicationProfile) -> (Vec<u16>, String) {
            let mut device: ZigbeeDevice<_, EndDevice> =
                ZigbeeDevice::builder(MockMac::new([0x22; 8]))
                    .endpoint(
                        1,
                        HOME_AUTOMATION_PROFILE_ID,
                        DeviceId::MAINS_POWER_OUTLET,
                        |ep| profile.configure_endpoint(ep),
                    )
                    .build();
            profile.configure_default_reporting(&mut device).unwrap();
            let clusters = device
                .bdb()
                .zdo()
                .find_endpoint(1)
                .unwrap()
                .input_clusters
                .to_vec();
            let mut reports = String::new();
            for cluster in [
                ClusterId::ON_OFF,
                ClusterId::ELECTRICAL_MEASUREMENT,
                ClusterId::METERING,
            ] {
                for attribute in 0..0x0600 {
                    if let Some(config) = device.reporting().get_config(
                        1,
                        cluster.0,
                        ReportDirection::Send,
                        AttributeId(attribute),
                    ) {
                        reports += &format!("{cluster:?} {config:?}\n");
                    }
                }
            }
            (clusters, reports)
        }

        let core = SmartPlug::new(SmartPlugReporting::default()).with_metering(UNIT_KWH, 1, 1_000);
        let core = DeviceProfile::new(
            1,
            HOME_AUTOMATION_PROFILE_ID,
            DeviceId::MAINS_POWER_OUTLET,
            core,
        );
        let plug = ZigbeePlug::new(SmartPlugReporting::default()).into_device_profile(1);
        let (clusters, reports) = describe(&plug);
        assert_eq!(reports.lines().count(), 6);
        assert_eq!((clusters, reports), describe(&core));
    }
}
