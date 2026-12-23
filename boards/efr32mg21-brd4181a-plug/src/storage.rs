//! Exclusive raw onboard-flash ownership.

use efr32s2_hal::flash::Efr32s2Flash;

/// Exclusive onboard-flash token produced only by `BoardResources::take`.
///
/// Partition ranges and journal formats belong to the selected product.
pub struct StorageToken(Efr32s2Flash);

impl StorageToken {
    pub(crate) const fn new(flash: Efr32s2Flash) -> Self {
        Self(flash)
    }

    pub fn into_flash(self) -> Efr32s2Flash {
        self.0
    }
}
