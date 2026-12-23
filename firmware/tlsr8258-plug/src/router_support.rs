//! Geometry-aware factory identity and flash-voltage setup.

use tlsr8258_hal::flash::{FlashGeometry, IEEE_SOURCE_FACTORY};

/// Attempts to read the factory address before the plug gives up.
const IDENTITY_ATTEMPTS: usize = 5;

/// Read the factory EUI-64 of the product's declared flash geometry.
///
/// The fitted JEDEC capacity is verified before the factory sector is read, so
/// an image built for the other capacity cannot accept ordinary flash bytes as
/// an identity.
///
/// Only the factory address counts, read twice with the same result. The HAL
/// would otherwise substitute an address derived from the flash ID, or one
/// constant shared by all chips. The plug would then discard its network
/// because it believes to be another device. `None` is the caller's
/// fail-closed path: relay off, network state untouched.
pub fn factory_ieee(flash_capacity: u32) -> Option<[u8; 8]> {
    let geometry = FlashGeometry::from_capacity(flash_capacity as usize)?;
    let mut previous = None;
    for _ in 0..IDENTITY_ATTEMPTS {
        let mut address = [0u8; 8];
        let source = tlsr8258_hal::flash::factory_ieee_for(geometry, &mut address);
        let current = (source == Ok(IEEE_SOURCE_FACTORY)).then_some(address);
        if current.is_some() && current == previous {
            return current;
        }
        previous = current;
    }
    None
}

/// Install Telink's real Zbit flash-voltage guard — an ADC-sampled,
/// output-high PC5 VBAT measurement taken before every program/erase of a
/// Zbit-branded part — using this product's declared flash capacity to
/// load the matching factory ADC calibration.
///
/// # Why this replaces a constant/fake voltage callback
///
/// `tlsr8258-hal::flash::ensure_safe_flash` already fails closed
/// (`FlashError::VoltageGuardUnavailable`) on every Zbit program/erase
/// until a real guard is installed — this repository has never wired in
/// a fabricated fixed reading (e.g. a constant 3300 mV) in its place. This
/// function installs the actual measurement path
/// (`tlsr8258_hal::adc::Adc::new` + `Adc::install_flash_voltage_guard`)
/// so that fail-closed default is replaced by a real reading rather than
/// staying permanently unavailable on hardware that does have Zbit flash
/// fitted.
///
/// # Failure handling
///
/// Returns `false` — the caller's fail-closed path — when either
/// `flash_capacity` has no known [`FlashGeometry`], `Adc::new`'s JEDEC/
/// geometry verification fails, or installing the guard itself fails
/// (e.g. an ADC hardware-initialization error). Every one of those is a
/// reason not to trust this board's storage-safety envelope, so the
/// caller must not proceed to open or write persistent storage; there is
/// no fallback that opens storage without the guard "just in case" the
/// fitted part turns out not to be Zbit-branded (the HAL's own
/// `ensure_safe_flash` already handles that non-Zbit case safely on its
/// own, without any guard being installed at all).
pub fn install_flash_voltage_guard(
    adc: tlsr8258_hal::peripherals::Adc,
    pin: tlsr8258_hal::gpio::Pin,
    flash_capacity: u32,
) -> bool {
    let geometry = match FlashGeometry::from_capacity(flash_capacity as usize) {
        Some(geometry) => geometry,
        None => return false,
    };
    match tlsr8258_hal::adc::Adc::new(adc, geometry) {
        Ok(adc) => adc.install_flash_voltage_guard(pin).is_ok(),
        Err(_) => false,
    }
}
