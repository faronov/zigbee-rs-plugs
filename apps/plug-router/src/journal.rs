//! The journals of the network stack, on sectors that are erased ahead of time.

use embedded_storage::nor_flash::NorFlash;
use zigbee_plug_controller::{FlashWork, Moments, Search, Sectors};
#[cfg(feature = "router")]
use zigbee_runtime::child_store::{
    ChildStoreError, ChildTableJournal, ChildTableStore, PersistentChildTable, RamChildTableStore,
};
#[cfg(feature = "green-power")]
use zigbee_runtime::gp_store::{
    GpProxyJournal, GpProxyStore, GpStoreError, PersistentGpProxyTable,
};
use zigbee_runtime::security_journal::SecurityStateJournal;
use zigbee_runtime::security_store::{
    PersistentReplayCounter, PersistentSecurityState, RamSecurityStateStore,
    ReplayCounterTombstone, SecurityStateStore, SecurityStoreError,
};

use crate::capabilities::LocalControl;

/// What a store does between its calls.
pub trait SpareSector {
    /// Erase the sector that is needed next, if this is a good moment. Called in
    /// every pass of the main loop.
    fn prepare(&mut self) {}
}

impl SpareSector for RamSecurityStateStore {}
#[cfg(feature = "router")]
impl SpareSector for RamChildTableStore {}

/// The moments that the plug's control service allows.
pub struct AllowedMoments<L>(pub L);

impl<L: LocalControl> Moments for AllowedMoments<L> {
    fn run<R>(
        &mut self,
        work: FlashWork,
        search: &mut Search,
        step: &mut impl FnMut() -> R,
    ) -> Option<R> {
        self.0
            .with_control(|control, now_ms| control.allows(now_ms, work, search).then(step))
    }
}

/// A journal on [`Sectors`] that tells them where its newest record is.
pub struct Prepared<J>(J);

impl<J> Prepared<J> {
    pub const fn new(journal: J) -> Self {
        Self(journal)
    }
}

impl<J: Journal> Prepared<J> {
    fn write<T, E>(&mut self, write: impl FnOnce(&mut J) -> Result<T, E>) -> Result<T, E> {
        self.0.sectors().begin();
        let result = write(&mut self.0);
        self.0.sectors().finish(result.is_ok());
        result
    }
}

impl<J: Journal> SpareSector for Prepared<J> {
    fn prepare(&mut self) {
        self.0.sectors().prepare();
    }
}

/// A journal with its complete newest state in the sector it wrote last.
pub trait Journal {
    type Flash: NorFlash;
    type Moments: Moments;

    fn sectors(&self) -> &Sectors<Self::Flash, Self::Moments>;
}

impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize> Journal
    for SecurityStateJournal<Sectors<F, M>, SECTOR_SIZE>
{
    type Flash = F;
    type Moments = M;

    fn sectors(&self) -> &Sectors<F, M> {
        self.storage()
    }
}

impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize>
    Prepared<SecurityStateJournal<Sectors<F, M>, SECTOR_SIZE>>
{
    /// Once after a start, while the relay is open: find out where the newest
    /// record is by writing it again, and erase the next sector. Without that the
    /// first store might have to wait for an erase. A failure changes nothing that
    /// was stored.
    pub fn locate(&mut self) {
        match self.load() {
            Ok(Some(state)) => {
                let _ = self.store(&state);
            }
            Ok(None) => self.0.sectors().note_empty(),
            Err(_) => {}
        }
        self.prepare();
    }
}

impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize> SecurityStateStore
    for Prepared<SecurityStateJournal<Sectors<F, M>, SECTOR_SIZE>>
{
    fn load(&mut self) -> Result<Option<PersistentSecurityState>, SecurityStoreError> {
        self.0.load()
    }

    fn store(&mut self, state: &PersistentSecurityState) -> Result<(), SecurityStoreError> {
        self.write(|journal| journal.store(state))
    }

    fn visit_replay_counters(
        &mut self,
        visitor: &mut dyn FnMut(PersistentReplayCounter),
    ) -> Result<(), SecurityStoreError> {
        self.0.visit_replay_counters(visitor)
    }

    fn commit_replay_counter(
        &mut self,
        replay: PersistentReplayCounter,
    ) -> Result<(), SecurityStoreError> {
        self.write(|journal| journal.commit_replay_counter(replay))
    }

    fn tombstone_replay_counters(
        &mut self,
        tombstone: ReplayCounterTombstone,
    ) -> Result<(), SecurityStoreError> {
        self.write(|journal| journal.tombstone_replay_counters(tombstone))
    }

    fn retain_replay_counters(
        &mut self,
        retain: &dyn Fn(PersistentReplayCounter) -> bool,
    ) -> Result<usize, SecurityStoreError> {
        self.write(|journal| journal.retain_replay_counters(retain))
    }
}

#[cfg(feature = "router")]
impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize> Journal
    for ChildTableJournal<Sectors<F, M>, SECTOR_SIZE>
{
    type Flash = F;
    type Moments = M;

    fn sectors(&self) -> &Sectors<F, M> {
        self.storage()
    }
}

#[cfg(feature = "router")]
impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize>
    Prepared<ChildTableJournal<Sectors<F, M>, SECTOR_SIZE>>
{
    /// As for the security journal.
    pub fn locate(&mut self) {
        match self.load() {
            Ok(Some(table)) => {
                let _ = self.store(&table);
            }
            Ok(None) => self.0.sectors().note_empty(),
            Err(_) => {}
        }
        self.prepare();
    }
}

#[cfg(feature = "router")]
impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize> ChildTableStore
    for Prepared<ChildTableJournal<Sectors<F, M>, SECTOR_SIZE>>
{
    fn load(&mut self) -> Result<Option<PersistentChildTable>, ChildStoreError> {
        self.0.load()
    }

    fn store(&mut self, table: &PersistentChildTable) -> Result<(), ChildStoreError> {
        self.write(|journal| journal.store(table))
    }
}

/// On borrowed sectors: the router takes the store as `dyn GpProxyStore`, so the
/// main loop calls [`Sectors::prepare`] itself.
#[cfg(feature = "green-power")]
impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize> Journal
    for GpProxyJournal<&Sectors<F, M>, SECTOR_SIZE>
{
    type Flash = F;
    type Moments = M;

    fn sectors(&self) -> &Sectors<F, M> {
        self.storage()
    }
}

#[cfg(feature = "green-power")]
impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize>
    Prepared<GpProxyJournal<&Sectors<F, M>, SECTOR_SIZE>>
{
    /// As for the security journal, but this one writes nothing for a table that
    /// is stored already. It says where it is instead.
    #[inline(never)]
    pub fn locate(&mut self) {
        let mut table = PersistentGpProxyTable::default();
        match (self.load_into(&mut table), self.0.newest_sector()) {
            (Ok(true), Some(start)) => self.0.sectors().note_newest(start),
            (Ok(false), _) => self.0.sectors().note_empty(),
            _ => {}
        }
        self.prepare();
    }
}

#[cfg(feature = "green-power")]
impl<F: NorFlash, M: Moments, const SECTOR_SIZE: usize> GpProxyStore
    for Prepared<GpProxyJournal<&Sectors<F, M>, SECTOR_SIZE>>
{
    /// May write: a table that older firmware could not read is repaired.
    fn load_into(&mut self, table: &mut PersistentGpProxyTable) -> Result<bool, GpStoreError> {
        self.write(|journal| journal.load_into(table))
    }

    fn store(&mut self, table: &PersistentGpProxyTable) -> Result<(), GpStoreError> {
        self.write(|journal| journal.store(table))
    }
}
