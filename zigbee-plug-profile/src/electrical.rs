//! Electrical Measurement (0x0B04) with exactly what a plug measures.
//!
//! The core's cluster also carries DC, reactive and apparent power, power
//! factor and a fixed 50 Hz. A plug measures none of these, so a client would
//! show readings that are always zero, and each one costs 56 bytes of RAM.

use zigbee_zcl::attribute::{AttributeAccess, AttributeDefinition, AttributeStore};
use zigbee_zcl::clusters::electrical::{
    ATTR_AC_CURRENT_DIVISOR, ATTR_AC_CURRENT_MULTIPLIER, ATTR_AC_POWER_DIVISOR,
    ATTR_AC_POWER_MULTIPLIER, ATTR_AC_VOLTAGE_DIVISOR, ATTR_AC_VOLTAGE_MULTIPLIER,
    ATTR_ACTIVE_POWER, ATTR_MEASUREMENT_TYPE, ATTR_RMS_CURRENT, ATTR_RMS_VOLTAGE,
};
use zigbee_zcl::clusters::{AttributeStoreAccess, AttributeStoreMutAccess, Cluster};
use zigbee_zcl::data_types::{ZclDataType, ZclValue};
use zigbee_zcl::{AttributeId, ClusterId, CommandId, ZclStatus};

/// MeasurementType, as the core's cluster reports it.
const MEASUREMENT_TYPE: u32 = 0x0000_0008;

const fn attribute(
    id: AttributeId,
    data_type: ZclDataType,
    access: AttributeAccess,
    name: &'static str,
) -> AttributeDefinition {
    AttributeDefinition {
        id,
        data_type,
        access,
        name,
    }
}

const fn scale(id: AttributeId, name: &'static str) -> AttributeDefinition {
    attribute(id, ZclDataType::U16, AttributeAccess::ReadOnly, name)
}

/// Every attribute with its first value: decivolts, milliamperes and watts.
const ATTRIBUTES: [(AttributeDefinition, ZclValue); 10] = {
    use AttributeAccess::{ReadOnly, Reportable};
    [
        (
            attribute(
                ATTR_MEASUREMENT_TYPE,
                ZclDataType::U32,
                ReadOnly,
                "MeasurementType",
            ),
            ZclValue::U32(MEASUREMENT_TYPE),
        ),
        (
            attribute(ATTR_RMS_VOLTAGE, ZclDataType::U16, Reportable, "RMSVoltage"),
            ZclValue::U16(0),
        ),
        (
            attribute(ATTR_RMS_CURRENT, ZclDataType::U16, Reportable, "RMSCurrent"),
            ZclValue::U16(0),
        ),
        (
            attribute(
                ATTR_ACTIVE_POWER,
                ZclDataType::I16,
                Reportable,
                "ActivePower",
            ),
            ZclValue::I16(0),
        ),
        (
            scale(ATTR_AC_VOLTAGE_MULTIPLIER, "ACVoltageMultiplier"),
            ZclValue::U16(1),
        ),
        (
            scale(ATTR_AC_VOLTAGE_DIVISOR, "ACVoltageDivisor"),
            ZclValue::U16(10),
        ),
        (
            scale(ATTR_AC_CURRENT_MULTIPLIER, "ACCurrentMultiplier"),
            ZclValue::U16(1),
        ),
        (
            scale(ATTR_AC_CURRENT_DIVISOR, "ACCurrentDivisor"),
            ZclValue::U16(1_000),
        ),
        (
            scale(ATTR_AC_POWER_MULTIPLIER, "ACPowerMultiplier"),
            ZclValue::U16(1),
        ),
        (
            scale(ATTR_AC_POWER_DIVISOR, "ACPowerDivisor"),
            ZclValue::U16(1),
        ),
    ]
};

/// Single-phase AC voltage, current and active power, with their scaling.
pub struct PlugElectrical {
    store: AttributeStore<{ ATTRIBUTES.len() }>,
}

impl Default for PlugElectrical {
    fn default() -> Self {
        Self::new()
    }
}

impl PlugElectrical {
    pub fn new() -> Self {
        let mut store = AttributeStore::new();
        for (definition, value) in ATTRIBUTES {
            // Cannot fail: the store has exactly one slot per table entry.
            let _ = store.register(definition, value);
        }
        Self { store }
    }

    pub fn set_measurements(&mut self, decivolts: u16, milliamperes: u16, watts: i16) {
        for (id, value) in [
            (ATTR_RMS_VOLTAGE, ZclValue::U16(decivolts)),
            (ATTR_RMS_CURRENT, ZclValue::U16(milliamperes)),
            (ATTR_ACTIVE_POWER, ZclValue::I16(watts)),
        ] {
            let _ = self.store.set_raw(id, value);
        }
    }
}

impl Cluster for PlugElectrical {
    fn cluster_id(&self) -> ClusterId {
        ClusterId::ELECTRICAL_MEASUREMENT
    }

    fn handle_command(
        &mut self,
        _: CommandId,
        _: &[u8],
    ) -> Result<heapless::Vec<u8, 64>, ZclStatus> {
        Err(ZclStatus::UnsupClusterCommand)
    }

    fn attributes(&self) -> &dyn AttributeStoreAccess {
        &self.store
    }

    fn attributes_mut(&mut self) -> &mut dyn AttributeStoreMutAccess {
        &mut self.store
    }

    /// Nothing to reset: live measurements and fixed scaling only.
    fn reset_to_factory_defaults(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_only_what_the_plug_measures() {
        let cluster = PlugElectrical::new();
        let ids = cluster.attributes().all_ids();
        assert_eq!(
            ids.as_slice(),
            &[
                ATTR_MEASUREMENT_TYPE,
                ATTR_RMS_VOLTAGE,
                ATTR_RMS_CURRENT,
                ATTR_ACTIVE_POWER,
                ATTR_AC_VOLTAGE_MULTIPLIER,
                ATTR_AC_VOLTAGE_DIVISOR,
                ATTR_AC_CURRENT_MULTIPLIER,
                ATTR_AC_CURRENT_DIVISOR,
                ATTR_AC_POWER_MULTIPLIER,
                ATTR_AC_POWER_DIVISOR,
            ]
        );
    }

    /// Same types, access and names as the core's cluster, so a client sees no
    /// difference in the attributes that remain.
    #[test]
    fn shared_attributes_match_the_core_cluster() {
        let core = zigbee_zcl::clusters::electrical::ElectricalMeasurementCluster::new();
        for (definition, value) in ATTRIBUTES {
            let expected = core.attributes().find(definition.id).unwrap();
            assert_eq!(definition.data_type, expected.data_type);
            assert_eq!(definition.access, expected.access);
            assert_eq!(definition.name, expected.name);
            assert_eq!(value.data_type(), definition.data_type);
        }
        assert_eq!(
            core.attributes().get(ATTR_MEASUREMENT_TYPE),
            Some(&ZclValue::U32(MEASUREMENT_TYPE))
        );
    }

    #[test]
    fn measurements_cannot_be_written_by_a_client() {
        let mut cluster = PlugElectrical::new();
        assert_eq!(
            cluster
                .attributes_mut()
                .set(ATTR_RMS_VOLTAGE, ZclValue::U16(1)),
            Err(ZclStatus::ReadOnly)
        );
    }
}
