//! `target_arch = "tc32"`-only `NorFlash` wrapper and persistence wiring.
//!
//! This module is compiled only for the real TLSR8258 target because it
//! wraps the bounded `tlsr8258_hal::flash::FlashRegion`, which itself only
//! exists for `target_arch = "tc32"` (it drives real MSPI registers).
//! Everything here is therefore validated by `cargo build`/`cargo check` for
//! the `tc32` target only — it has not been exercised on TLSR8258 hardware
//! from this crate. The host-testable model of the same partition bounds
//! rule lives in [`crate::checked_partition_offset`].

use embedded_storage::nor_flash::{ErrorType, NorFlash, ReadNorFlash};
use tlsr8258_hal::flash::{FlashError, FlashRegion};
use zigbee_plug_controller::{Moments, Sectors};
use zigbee_plug_hardware::FlashLayout;
use zigbee_runtime::child_store::{CHILD_JOURNAL_SECTOR_SIZE, ChildTableJournal};
use zigbee_runtime::security_journal::{SECURITY_JOURNAL_SECTOR_SIZE, SecurityStateJournal};

use crate::{AppNvPartition, ChildTablePartition, SecurityPartition, stack_guard};

const SECTOR_A: u32 = 0;
const SECTOR_B: u32 = FlashRegion::ERASE_SIZE as u32;

const _: () = assert!(CHILD_JOURNAL_SECTOR_SIZE == FlashRegion::ERASE_SIZE);
const _: () = assert!(SECURITY_JOURNAL_SECTOR_SIZE == FlashRegion::ERASE_SIZE);

/// Selects one partition of a [`FlashLayout`]. Implemented only by this
/// crate's single-use partition tokens.
pub trait Partition: crate::sealed::Sealed {
    fn region(layout: FlashLayout) -> zigbee_plug_hardware::FlashRegion;
}

macro_rules! partition {
    ($token:ident, $field:ident) => {
        impl crate::sealed::Sealed for $token {}
        impl Partition for $token {
            fn region(layout: FlashLayout) -> zigbee_plug_hardware::FlashRegion {
                layout.$field
            }
        }
    };
}
partition!(ChildTablePartition, child_table_journal);
partition!(AppNvPartition, application_nv);
partition!(SecurityPartition, security_journal);

/// A single bounded TLSR8258 flash partition, distinguished by its token `P`.
///
/// The storage itself is the HAL's sector-aligned [`FlashRegion`], which
/// rejects every access outside the partition before a flash command is
/// issued, so persistence code never holds a whole-chip flash handle. Every
/// erase and program first checks the SVC stack guard, so a stack overflow
/// can never reach persistent state.
pub struct PartitionFlash<P> {
    flash: FlashRegion,
    _token: P,
}

impl<P: Partition> PartitionFlash<P> {
    /// Consume `token` and build its bounded window in `layout`.
    #[allow(unsafe_code)]
    fn new(token: P, layout: FlashLayout) -> Self {
        assert!(layout.validate().is_ok());
        let region = P::region(layout);
        assert!(region.size() >= 2 * SECTOR_B && region.size().is_multiple_of(SECTOR_B));
        // SAFETY: `layout.validate()` (asserted above, and const-asserted by
        // every product crate) proves the window lies inside the fitted
        // flash, after the firmware image and before the factory/calibration
        // sectors, and is disjoint from every other product partition. The
        // window is only built from a partition token that
        // `split_onboard_flash` mints exactly once, so no second handle
        // covers these sectors.
        let flash = unsafe { FlashRegion::new(region.start, region.size() as usize) };
        Self {
            flash,
            _token: token,
        }
    }
}

impl<P> ErrorType for PartitionFlash<P> {
    type Error = FlashError;
}

impl<P> ReadNorFlash for PartitionFlash<P> {
    const READ_SIZE: usize = FlashRegion::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        self.flash.read(offset, bytes)
    }

    fn capacity(&self) -> usize {
        self.flash.size()
    }
}

impl<P> NorFlash for PartitionFlash<P> {
    const WRITE_SIZE: usize = FlashRegion::WRITE_SIZE;
    const ERASE_SIZE: usize = FlashRegion::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        stack_guard::check();
        self.flash.erase(from, to)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        stack_guard::check();
        self.flash.write(offset, bytes)
    }
}

/// Durable Zigbee child-table journal.
pub type ChildStore<M> = ChildTableJournal<Sectors<PartitionFlash<ChildTablePartition>, M>>;
/// The plug state, written by the control interrupt and the main loop.
pub type PlugStateFlash = PartitionFlash<AppNvPartition>;
/// Zigbee security-counter journal store.
pub type SecurityStore<M> = SecurityStateJournal<Sectors<PartitionFlash<SecurityPartition>, M>>;

/// Build the durable child-table journal over `layout`'s partition.
pub fn child_table_store<M: Moments>(
    token: ChildTablePartition,
    layout: FlashLayout,
    moments: M,
) -> ChildStore<M> {
    let sectors = Sectors::new(PartitionFlash::new(token, layout), moments);
    ChildTableJournal::new(sectors, SECTOR_A, SECTOR_B)
}

/// The plug state's partition in `layout`.
pub fn plug_state(token: AppNvPartition, layout: FlashLayout) -> PlugStateFlash {
    PartitionFlash::new(token, layout)
}

/// Build the Zigbee security-counter journal over `layout`'s partition.
pub fn security_store<M: Moments>(
    token: SecurityPartition,
    layout: FlashLayout,
    moments: M,
) -> SecurityStore<M> {
    let sectors = Sectors::new(PartitionFlash::new(token, layout), moments);
    SecurityStateJournal::new(sectors, SECTOR_A, SECTOR_B)
}
