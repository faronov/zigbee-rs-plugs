#![no_std]

/// The fitted board of this product.
pub use tlsr8258_ts011f_bl0942 as board;
use zigbee_plug_core::ProtectionConfig;
use zigbee_plug_hardware::{Evidence, ProductProfile, StockOtaFingerprint, TLSR8258_1M_LAYOUT};

pub const PROTECTION_CONFIG: ProtectionConfig = ProtectionConfig::DEFAULT;

pub const PRODUCT: ProductProfile = ProductProfile {
    slug: "tz3000-gjnozsaz-1m",
    model: "TS011F-gjnozsaz",
    stock_manufacturer: Some("_TZ3000_gjnozsaz"),
    stock_model: "TS011F",
    flash: TLSR8258_1M_LAYOUT,
    stock_ota: Some(StockOtaFingerprint {
        manufacturer_code: 0x1141,
        image_type: 0xD3A3,
    }),
    evidence: Evidence::Documented,
    disabled: None,
};

const _: () = assert!(PRODUCT.validate().is_ok());
const _: () = assert!(PROTECTION_CONFIG.is_within_rating());
