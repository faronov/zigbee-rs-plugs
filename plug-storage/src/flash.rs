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
use zigbee_plug_hardware::{FlashLayout, TLSR8258_1M_LAYOUT, TLSR8258_512K_LAYOUT};
use zigbee_runtime::child_store::{CHILD_JOURNAL_SECTOR_SIZE, ChildTableJournal};
use zigbee_runtime::gp_store::{GP_PROXY_JOURNAL_SECTOR_SIZE, GpProxyJournal};
use zigbee_runtime::security_journal::{SECURITY_JOURNAL_SECTOR_SIZE, SecurityStateJournal};

use crate::{
    AppNvPartition, ChildTablePartition, GpProxyPartition, SecurityPartition, stack_guard,
};

const SECTOR_A: u32 = 0;
const SECTOR_B: u32 = FlashRegion::ERASE_SIZE as u32;

const _: () = assert!(CHILD_JOURNAL_SECTOR_SIZE == FlashRegion::ERASE_SIZE);
const _: () = assert!(GP_PROXY_JOURNAL_SECTOR_SIZE == FlashRegion::ERASE_SIZE);
const _: () = assert!(SECURITY_JOURNAL_SECTOR_SIZE == FlashRegion::ERASE_SIZE);

/// Names one partition. Implemented only by this crate's single-use partition
/// tokens.
///
/// The place is the same in every layout, so it is a constant. An address in RAM
/// for each partition would cost 8 bytes, and could go wrong.
pub trait Partition: crate::sealed::Sealed {
    const REGION: zigbee_plug_hardware::FlashRegion;
}

macro_rules! partition {
    ($token:ident, $field:ident) => {
        impl crate::sealed::Sealed for $token {}
        impl Partition for $token {
            const REGION: zigbee_plug_hardware::FlashRegion = {
                let region = TLSR8258_1M_LAYOUT.$field;
                let other = TLSR8258_512K_LAYOUT.$field;
                assert!(region.start == other.start && region.end == other.end);
                assert!(region.size() >= 2 * SECTOR_B && region.size().is_multiple_of(SECTOR_B));
                region
            };
        }
    };
}
partition!(ChildTablePartition, child_table_journal);
partition!(AppNvPartition, application_nv);
partition!(GpProxyPartition, gp_proxy_journal);
partition!(SecurityPartition, security_journal);

/// A single bounded TLSR8258 flash partition, distinguished by its token `P`.
///
/// Every access goes through the HAL's sector-aligned [`FlashRegion`], which
/// rejects everything outside the partition before a flash command is
/// issued, so persistence code never holds a whole-chip flash handle. Every
/// erase and program first checks the SVC stack guard, so a stack overflow
/// can never reach persistent state.
pub struct PartitionFlash<P> {
    _token: P,
}

impl<P: Partition> PartitionFlash<P> {
    /// Consume `token`: the only handle of its partition.
    fn new(token: P, layout: FlashLayout) -> Self {
        assert!(layout == TLSR8258_1M_LAYOUT || layout == TLSR8258_512K_LAYOUT);
        Self { _token: token }
    }

    #[allow(unsafe_code)]
    fn region(&mut self) -> FlashRegion {
        // SAFETY: both layouts pass `validate` (asserted below), which proves the
        // window lies inside the fitted flash, after the firmware image and
        // before the factory/calibration sectors, and is disjoint from every
        // other product partition. `self` owns a partition token that
        // `split_onboard_flash` mints exactly once, and this region ends with
        // the borrow of `self`, so no second handle covers these sectors.
        unsafe { FlashRegion::new(P::REGION.start, P::REGION.size() as usize) }
    }
}

const _: () = assert!(TLSR8258_1M_LAYOUT.validate().is_ok());
const _: () = assert!(TLSR8258_512K_LAYOUT.validate().is_ok());

impl<P> ErrorType for PartitionFlash<P> {
    type Error = FlashError;
}

impl<P: Partition> ReadNorFlash for PartitionFlash<P> {
    const READ_SIZE: usize = FlashRegion::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        self.region().read(offset, bytes)
    }

    fn capacity(&self) -> usize {
        P::REGION.size() as usize
    }
}

impl<P: Partition> NorFlash for PartitionFlash<P> {
    const WRITE_SIZE: usize = FlashRegion::WRITE_SIZE;
    const ERASE_SIZE: usize = FlashRegion::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        stack_guard::check();
        self.region().erase(from, to)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        stack_guard::check();
        self.region().write(offset, bytes)
    }
}

/// Durable Zigbee child-table journal.
pub type ChildStore<M> = ChildTableJournal<Sectors<PartitionFlash<ChildTablePartition>, M>>;
/// The Green Power Proxy Table's sectors, which the main loop prepares.
pub type GpProxySectors<M> = Sectors<PartitionFlash<GpProxyPartition>, M>;
/// Durable Green Power Proxy Table journal.
pub type GpProxyStore<'a, M> = GpProxyJournal<&'a GpProxySectors<M>>;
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

/// The Green Power Proxy Table's sectors in `layout`.
pub fn gp_proxy_sectors<M: Moments>(
    token: GpProxyPartition,
    layout: FlashLayout,
    moments: M,
) -> GpProxySectors<M> {
    Sectors::new(PartitionFlash::new(token, layout), moments)
}

/// Build the durable Green Power Proxy Table journal on its sectors.
pub fn gp_proxy_store<M: Moments>(sectors: &GpProxySectors<M>) -> GpProxyStore<'_, M> {
    GpProxyJournal::new(sectors, SECTOR_A, SECTOR_B)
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
