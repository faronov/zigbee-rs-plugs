//! Product-owned flash partitions and the crash-safe security journal.
//!
//! The End Device role intentionally has no child-table store. Application
//! state owns `0x78000..0x7BFFF`; security owns `0x7C000..0x7FFFF`.

use core::{cell::RefCell, marker::PhantomData};

use efr32mg21_brd4181a_plug::storage::StorageToken;
use efr32s2_hal::flash::{Efr32s2Flash, FLASH_CAPACITY, FLASH_PAGE_SIZE, FlashError};
use embedded_storage::nor_flash::{ErrorType, NorFlash, ReadNorFlash};
use static_cell::StaticCell;
use zigbee_plug_controller::{Moments, Sectors};
use zigbee_runtime::security_journal::SecurityStateJournal;

pub const APPLICATION_FLASH_START: u32 = 0x0007_8000;
pub const APPLICATION_FLASH_SIZE: usize = 16 * 1024;
pub const APPLICATION_FLASH_END: u32 = APPLICATION_FLASH_START + APPLICATION_FLASH_SIZE as u32;
pub const SECURITY_FLASH_START: u32 = 0x0007_C000;
pub const SECURITY_FLASH_SIZE: usize = 16 * 1024;
pub const SECURITY_FLASH_END: u32 = SECURITY_FLASH_START + SECURITY_FLASH_SIZE as u32;

const SECURITY_SECTOR_SIZE: usize = FLASH_PAGE_SIZE;
const SECURITY_SECTOR_A: u32 = 0;
const SECURITY_SECTOR_B: u32 = SECURITY_SECTOR_SIZE as u32;

const _: () = assert!(APPLICATION_FLASH_START == 0x0007_8000);
const _: () = assert!(APPLICATION_FLASH_SIZE == 2 * FLASH_PAGE_SIZE);
const _: () = assert!(APPLICATION_FLASH_END == SECURITY_FLASH_START);
const _: () = assert!(SECURITY_FLASH_SIZE == 2 * SECURITY_SECTOR_SIZE);
const _: () = assert!(SECURITY_SECTOR_SIZE == FLASH_PAGE_SIZE);
const _: () = assert!(SECURITY_FLASH_END as usize == FLASH_CAPACITY);

/// Caller-owned one-time slot for the physical flash-controller token.
pub struct FlashStorageCell {
    inner: StaticCell<RefCell<Efr32s2Flash>>,
}

impl FlashStorageCell {
    pub const fn new() -> Self {
        Self {
            inner: StaticCell::new(),
        }
    }
}

impl Default for FlashStorageCell {
    fn default() -> Self {
        Self::new()
    }
}

pub enum ApplicationRegion {}
pub enum SecurityRegion {}

pub type ApplicationFlash = PartitionFlash<ApplicationRegion>;
pub type SecurityFlash = PartitionFlash<SecurityRegion>;

/// Product-owned, type-distinguished bounds-checked view of internal flash.
pub struct PartitionFlash<Region> {
    flash: &'static RefCell<Efr32s2Flash>,
    start: u32,
    size: usize,
    _region: PhantomData<Region>,
}

impl<Region> PartitionFlash<Region> {
    const fn new(flash: &'static RefCell<Efr32s2Flash>, start: u32, size: usize) -> Self {
        Self {
            flash,
            start,
            size,
            _region: PhantomData,
        }
    }

    fn physical_offset(&self, offset: u32, length: usize) -> Result<u32, FlashError> {
        (offset as usize)
            .checked_add(length)
            .filter(|end| *end <= self.size)
            .ok_or(FlashError::OutOfBounds)?;
        self.start
            .checked_add(offset)
            .ok_or(FlashError::OutOfBounds)
    }
}

impl<Region> ErrorType for PartitionFlash<Region> {
    type Error = FlashError;
}

impl<Region> ReadNorFlash for PartitionFlash<Region> {
    const READ_SIZE: usize = Efr32s2Flash::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let physical = self.physical_offset(offset, bytes.len())?;
        self.flash
            .try_borrow_mut()
            .map_err(|_| FlashError::Controller)?
            .read(physical, bytes)
    }

    fn capacity(&self) -> usize {
        self.size
    }
}

impl<Region> NorFlash for PartitionFlash<Region> {
    const WRITE_SIZE: usize = Efr32s2Flash::WRITE_SIZE;
    const ERASE_SIZE: usize = Efr32s2Flash::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        if from >= to {
            return Err(FlashError::OutOfBounds);
        }
        let length = usize::try_from(to - from).map_err(|_| FlashError::OutOfBounds)?;
        let physical_from = self.physical_offset(from, length)?;
        let physical_to = physical_from
            .checked_add(to - from)
            .ok_or(FlashError::OutOfBounds)?;
        self.flash
            .try_borrow_mut()
            .map_err(|_| FlashError::Controller)?
            .erase(physical_from, physical_to)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        let physical = self.physical_offset(offset, bytes.len())?;
        self.flash
            .try_borrow_mut()
            .map_err(|_| FlashError::Controller)?
            .write(physical, bytes)
    }
}

pub type SecurityStore<M> = SecurityStateJournal<Sectors<SecurityFlash, M>, SECURITY_SECTOR_SIZE>;

/// The plug state's partition for `ControlService`, and the security journal.
///
/// The control interrupt writes the plug state. If the main loop is using the
/// flash at that moment, the borrow fails and the interrupt tries again.
/// `moments` tell the security journal when it may keep the interrupt waiting.
pub fn open_storage<M: Moments>(
    token: StorageToken,
    cell: &'static FlashStorageCell,
    moments: M,
) -> (ApplicationFlash, SecurityStore<M>) {
    let shared = cell.inner.init(RefCell::new(token.into_flash()));
    let application = PartitionFlash::new(shared, APPLICATION_FLASH_START, APPLICATION_FLASH_SIZE);
    let security = PartitionFlash::new(shared, SECURITY_FLASH_START, SECURITY_FLASH_SIZE);
    let security = SecurityStore::new_with_sector_size(
        Sectors::new(security, moments),
        SECURITY_SECTOR_A,
        SECURITY_SECTOR_B,
    );
    (application, security)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flash_map_matches_linker_and_has_no_child_partition() {
        assert_eq!(APPLICATION_FLASH_START, 0x0007_8000);
        assert_eq!(APPLICATION_FLASH_END, 0x0007_C000);
        assert_eq!(SECURITY_FLASH_START, 0x0007_C000);
        assert_eq!(SECURITY_FLASH_END, 0x0008_0000);

        let linker = include_str!("../link/memory.x");
        for literal in [
            "ORIGIN = 0x00078000",
            "ORIGIN = 0x0007C000",
            "_app_nv_start_",
            "_security_nv_start_",
        ] {
            assert!(linker.contains(literal), "missing linker literal {literal}");
        }
        assert!(!linker.to_ascii_lowercase().contains("child"));
    }
}
