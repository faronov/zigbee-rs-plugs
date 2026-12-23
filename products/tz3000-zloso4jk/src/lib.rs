#![no_std]

/// The fitted board of this product.
pub use tlsr8258_ts011f_bl0942 as board;
use zigbee_plug_core::ProtectionConfig;
use zigbee_plug_hardware::{Evidence, ProductProfile, StockOtaFingerprint, TLSR8258_1M_LAYOUT};

pub const PROTECTION_CONFIG: ProtectionConfig = ProtectionConfig::DEFAULT;

pub const PRODUCT: ProductProfile = ProductProfile {
    slug: "tz3000-zloso4jk",
    model: "TS011F-zloso4jk",
    stock_manufacturer: Some("_TZ3000_zloso4jk"),
    stock_model: "TS011F",
    flash: TLSR8258_1M_LAYOUT,
    stock_ota: Some(StockOtaFingerprint {
        manufacturer_code: 0x1141,
        image_type: 0xD3A3,
    }),
    evidence: Evidence::Documented,
    disabled: Some("no unit available: pin map and flash are assumed from the sibling products"),
};

const _: () = assert!(PRODUCT.validate().is_ok());
const _: () = assert!(PROTECTION_CONFIG.is_within_rating());
