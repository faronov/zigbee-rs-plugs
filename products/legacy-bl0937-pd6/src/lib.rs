#![no_std]

use bl0937::{Calibration, SelPolarity};
/// The fitted board of this product.
pub use tlsr8258_legacy_bl0937 as board;
use zigbee_plug_core::ProtectionConfig;
use zigbee_plug_hardware::{Evidence, ProductProfile, TLSR8258_1M_LAYOUT};

/// Reference component values of the board, not a per-unit calibration.
pub fn bl0937_calibration() -> Calibration {
    Calibration::from_components(1_000, 2_351_000, 3_200)
        .expect("legacy reference component constants are valid")
}
pub const BL0937_SEL_POLARITY: SelPolarity = SelPolarity::HighIsCurrent;

pub const PROTECTION_CONFIG: ProtectionConfig = ProtectionConfig::DEFAULT;

pub const PRODUCT: ProductProfile = ProductProfile {
    slug: "legacy-bl0937-pd6",
    model: "Plug-BL0937-PD6",
    stock_manufacturer: None,
    stock_model: "TS011F",
    flash: TLSR8258_1M_LAYOUT,
    stock_ota: None,
    evidence: Evidence::PinMapOnly,
    disabled: Some(
        "the BL0937 pulse capture loses edges, and the energy constant is about 555 times too small",
    ),
};

const _: () = assert!(PRODUCT.validate().is_ok());
const _: () = assert!(PROTECTION_CONFIG.is_within_rating());
