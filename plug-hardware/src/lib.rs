//! Shared hardware metadata types and product flash-layout catalogs.
//!
//! Concrete fitted pin maps live in board crates. This crate performs no
//! register access and contains no board-specific GPIO constants.

#![no_std]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Port {
    A,
    B,
    C,
    D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    pub port: Port,
    pub bit: u8,
}

impl Pin {
    pub const fn new(port: Port, bit: u8) -> Self {
        assert!(bit < 8);
        Self { port, bit }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveLevel {
    Low,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    pub pin: Pin,
    pub active: ActiveLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Input {
    pub pin: Pin,
    pub active: ActiveLevel,
    pub pull_up_ohms: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeteringPins {
    Bl0937 {
        cf: Pin,
        cf1: Pin,
        sel: Output,
    },
    Bl0942 {
        uart_tx: Pin,
        uart_rx: Pin,
        baud: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardProfile {
    pub name: &'static str,
    pub relay: Output,
    pub leds: &'static [Output],
    pub button: Input,
    pub metering: MeteringPins,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlashRegion {
    pub start: u32,
    pub end: u32,
}

impl FlashRegion {
    pub const fn new(start: u32, end: u32) -> Self {
        assert!(start < end);
        Self { start, end }
    }

    pub const fn size(self) -> u32 {
        self.end - self.start
    }
}

/// Product flash partitions, in ascending address order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlashLayout {
    pub capacity: u32,
    pub firmware: FlashRegion,
    /// Relay, fault, setting and energy. It takes most of the writes, so it is a
    /// ring of eight sectors.
    pub application_nv: FlashRegion,
    /// APS bindings, groups and application link keys. Without it a power cut
    /// loses direct bindings and groups; reports then go to the coordinator.
    pub aps_table_journal: FlashRegion,
    /// Green Power Proxy Table.
    pub gp_proxy_journal: FlashRegion,
    pub child_table_journal: FlashRegion,
    pub security_journal: FlashRegion,
    /// Stock network storage, bootloader marker, pin configuration and
    /// per-device factory records. Never written; no accessor exists.
    pub stock_protected: Option<FlashRegion>,
    pub factory_data: FlashRegion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    RegionOverlap,
    OutsideFlash,
}

impl FlashLayout {
    pub const fn validate(self) -> Result<(), LayoutError> {
        if self.factory_data.end > self.capacity {
            return Err(LayoutError::OutsideFlash);
        }
        if self.firmware.end > self.application_nv.start
            || self.application_nv.end > self.aps_table_journal.start
            || self.aps_table_journal.end > self.gp_proxy_journal.start
            || self.gp_proxy_journal.end > self.child_table_journal.start
            || self.child_table_journal.end > self.security_journal.start
            || self.security_journal.end > self.factory_data.start
        {
            return Err(LayoutError::RegionOverlap);
        }
        let stock_overlaps = match self.stock_protected {
            Some(stock) => {
                stock.start < self.security_journal.end || stock.end > self.factory_data.start
            }
            None => false,
        };
        if stock_overlaps {
            return Err(LayoutError::RegionOverlap);
        }
        Ok(())
    }

    /// Everything the firmware may ever erase or program, in one range. It lies
    /// between the image and the stock or factory records.
    pub const fn writable(self) -> FlashRegion {
        FlashRegion::new(self.application_nv.start, self.security_journal.end)
    }
}

pub const TLSR8258_512K_LAYOUT: FlashLayout = FlashLayout {
    capacity: 0x0008_0000,
    firmware: FlashRegion::new(0x0000_0000, 0x0006_4000),
    application_nv: FlashRegion::new(0x0006_4000, 0x0006_C000),
    aps_table_journal: FlashRegion::new(0x0006_C000, 0x0006_E000),
    gp_proxy_journal: FlashRegion::new(0x0006_E000, 0x0007_0000),
    child_table_journal: FlashRegion::new(0x0007_0000, 0x0007_2000),
    security_journal: FlashRegion::new(0x0007_4000, 0x0007_6000),
    stock_protected: None,
    factory_data: FlashRegion::new(0x0007_6000, 0x0007_8000),
};

pub const TLSR8258_1M_LAYOUT: FlashLayout = FlashLayout {
    capacity: 0x0010_0000,
    firmware: FlashRegion::new(0x0000_0000, 0x0006_4000),
    application_nv: FlashRegion::new(0x0006_4000, 0x0006_C000),
    aps_table_journal: FlashRegion::new(0x0006_C000, 0x0006_E000),
    gp_proxy_journal: FlashRegion::new(0x0006_E000, 0x0007_0000),
    child_table_journal: FlashRegion::new(0x0007_0000, 0x0007_2000),
    security_journal: FlashRegion::new(0x0007_4000, 0x0007_6000),
    stock_protected: Some(FlashRegion::new(0x000D_8000, 0x000F_E000)),
    factory_data: FlashRegion::new(0x000F_E000, 0x0010_0000),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StockOtaFingerprint {
    pub manufacturer_code: u16,
    pub image_type: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    Documented,
    Experimental,
    PinMapOnly,
}

/// Manufacturer name in the Basic cluster of every product.
pub const MANUFACTURER: &str = "Zigbee-RS";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProductProfile {
    pub slug: &'static str,
    /// Model identifier this firmware reports, with [`MANUFACTURER`].
    ///
    /// Not the stock pair: hubs match that to Tuya's own attributes, for
    /// example `0x8002` instead of the standard `StartUpOnOff`, and show
    /// functions this firmware does not have.
    pub model: &'static str,
    /// What the stock firmware reports, to recognise the hardware.
    pub stock_manufacturer: Option<&'static str>,
    pub stock_model: &'static str,
    pub flash: FlashLayout,
    pub stock_ota: Option<StockOtaFingerprint>,
    pub evidence: Evidence,
    /// Why no image may be built for this product, if so.
    pub disabled: Option<&'static str>,
}

impl ProductProfile {
    pub const fn validate(self) -> Result<(), LayoutError> {
        self.flash.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_layouts_are_non_overlapping() {
        for layout in [TLSR8258_512K_LAYOUT, TLSR8258_1M_LAYOUT] {
            assert_eq!(layout.validate(), Ok(()));
            assert_eq!(layout.firmware.end, layout.application_nv.start);
            assert_eq!(layout.application_nv.size(), 8 * 0x1000);
            assert_eq!(layout.application_nv.end, layout.aps_table_journal.start);
            for journal in [
                layout.aps_table_journal,
                layout.gp_proxy_journal,
                layout.child_table_journal,
                layout.security_journal,
            ] {
                assert_eq!(journal.size(), 0x2000);
            }
            // Outside the staging area of the stock bootloader.
            assert!(layout.application_nv.end <= 0x7_0000);
        }
    }

    #[test]
    fn the_writable_range_holds_the_journals_and_nothing_else() {
        for layout in [TLSR8258_512K_LAYOUT, TLSR8258_1M_LAYOUT] {
            let writable = layout.writable();
            for journal in [
                layout.application_nv,
                layout.aps_table_journal,
                layout.gp_proxy_journal,
                layout.child_table_journal,
                layout.security_journal,
            ] {
                assert!(writable.start <= journal.start && journal.end <= writable.end);
            }
            assert!(writable.start >= layout.firmware.end);
            assert!(writable.end <= layout.factory_data.start);
            assert!(
                layout
                    .stock_protected
                    .is_none_or(|stock| writable.end <= stock.start)
            );
        }
    }

    #[test]
    fn stock_records_on_1m_parts_are_never_product_storage() {
        let stock = TLSR8258_1M_LAYOUT.stock_protected.unwrap();
        // Bootloader marker, pin configuration, per-device record, credentials.
        for sector in [0x0F_7000, 0x0F_8000, 0x0F_9000, 0x0F_B000] {
            assert!(stock.start <= sector && sector < stock.end);
        }
        let mut overlapping = TLSR8258_1M_LAYOUT;
        overlapping.security_journal = FlashRegion::new(0x0F_7000, 0x0F_9000);
        assert_eq!(overlapping.validate(), Err(LayoutError::RegionOverlap));
    }
}
