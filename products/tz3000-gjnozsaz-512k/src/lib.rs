#![no_std]

/// The fitted board of this product.
pub use tlsr8258_ts011f_bl0942 as board;
use zigbee_plug_core::ProtectionConfig;
use zigbee_plug_hardware::{Evidence, ProductProfile, StockOtaFingerprint, TLSR8258_512K_LAYOUT};

pub const PROTECTION_CONFIG: ProtectionConfig = ProtectionConfig::DEFAULT;

pub const PRODUCT: ProductProfile = ProductProfile {
    slug: "tz3000-gjnozsaz-512k",
    model: "TS011F-gjnozsaz-512k",
    stock_manufacturer: Some("_TZ3000_gjnozsaz"),
    stock_model: "TS011F",
    flash: TLSR8258_512K_LAYOUT,
    stock_ota: Some(StockOtaFingerprint {
        manufacturer_code: 0x1286,
        image_type: 0x0002,
    }),
    evidence: Evidence::Experimental,
    disabled: Some(
        "CoolKit unit with a TLSR8656: running this image on that chip is unproven, and the 1 MiB image would brick it",
    ),
};

const _: () = assert!(PRODUCT.validate().is_ok());
const _: () = assert!(PROTECTION_CONFIG.is_within_rating());
