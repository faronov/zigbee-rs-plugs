//! Journals on two flash sectors, without an erase at a bad time.
//!
//! While a sector is erased, nothing else runs. The journals of the network
//! stack erase one inside the store that needs it. [`Sectors`] sits below such
//! a journal: it erases the sector that comes next ahead of time, and an erase
//! that is needed at once waits for the right moment. So does every page: see
//! [`ControlService::allows`](crate::ControlService::allows).
//!
//! A store returns when the data is in the flash, or with an error. It never
//! says "stored" for something that still waits.

use core::cell::RefCell;

use embedded_storage::nor_flash::{ErrorType, NorFlash, ReadNorFlash};

use crate::service::{FlashWork, Search};

/// A page program operation never crosses a multiple of this.
const PAGE: u32 = 256;

/// The control interrupt, seen from the main loop.
pub trait Moments {
    /// Run `step` with the interrupt masked if `work` is allowed now, and keep
    /// it masked until `step` has returned. `None` if it is not allowed.
    fn run<R>(
        &mut self,
        work: FlashWork,
        search: &mut Search,
        step: &mut impl FnMut() -> R,
    ) -> Option<R>;
}

/// The two sectors of one journal. The methods take `&self`, because a journal
/// lends its storage only for reading.
pub struct Sectors<F, M>(RefCell<Inner<F, M>>);

struct Inner<F, M> {
    flash: F,
    moments: M,
    /// The sector that was written last, and up to where.
    written: Option<(u8, u16)>,
    /// `written` holds the newest record: the journal has verified it.
    is_newest: bool,
    /// The other one was erased in this run and not written since. What an
    /// earlier run erased does not count: the power may have failed in it.
    spare_ready: bool,
    wrote: bool,
    search: Search,
}

impl<F: NorFlash, M: Moments> Sectors<F, M> {
    pub const fn new(flash: F, moments: M) -> Self {
        Self(RefCell::new(Inner {
            flash,
            moments,
            written: None,
            is_newest: false,
            spare_ready: false,
            wrote: false,
            search: Search::new(),
        }))
    }

    /// Before every call to the journal that can write.
    pub fn begin(&self) {
        self.0.borrow_mut().wrote = false;
    }

    /// After it. Only a journal that succeeded has its newest record where it
    /// wrote last; after a failure nobody knows.
    pub fn finish(&self, succeeded: bool) {
        let mut inner = self.0.borrow_mut();
        inner.is_newest = succeeded && (inner.is_newest || inner.wrote);
    }

    /// The journal holds nothing. Its first record goes into the first sector.
    pub fn note_empty(&self) {
        // As if the second one were full.
        self.note_newest(F::ERASE_SIZE as u32);
    }

    /// The journal has read its newest record from the sector at `start`. It is
    /// taken for full, because nobody has seen how far it is written.
    pub fn note_newest(&self, start: u32) {
        let mut inner = self.0.borrow_mut();
        inner.written = Some(((start / Inner::<F, M>::SECTOR) as u8, F::ERASE_SIZE as u16));
        inner.is_newest = true;
    }

    /// Erase the sector that the journal needs next, if it is not ready and
    /// this is a good moment. For every pass of the main loop.
    pub fn prepare(&self) {
        self.0.borrow_mut().prepare();
    }

    /// Whether the next change of sectors needs no erase.
    pub fn is_ready(&self) -> bool {
        self.0.borrow().spare_ready
    }
}

impl<F: NorFlash, M: Moments> Inner<F, M> {
    const SECTOR: u32 = F::ERASE_SIZE as u32;

    fn prepare(&mut self) {
        let Some((sector, end)) = self.written else {
            return;
        };
        if !self.is_newest || self.spare_ready {
            return;
        }
        let work = if u32::from(end) * 2 >= Self::SECTOR {
            FlashWork::EraseSoon
        } else {
            FlashWork::EraseAhead
        };
        let start = u32::from(1 - sector) * Self::SECTOR;
        let Self {
            flash,
            moments,
            search,
            ..
        } = self;
        // A failure shows when the journal needs the sector.
        self.spare_ready = matches!(
            moments.run(work, search, &mut || flash
                .erase(start, start + Self::SECTOR)),
            Some(Ok(()))
        );
    }

    fn step(
        &mut self,
        work: FlashWork,
        mut step: impl FnMut(&mut F) -> Result<(), F::Error>,
    ) -> Result<(), F::Error> {
        let Self {
            flash,
            moments,
            search,
            ..
        } = self;
        loop {
            if let Some(result) = moments.run(work, search, &mut || step(flash)) {
                return result;
            }
        }
    }

    /// Waits for a good moment, unless the sector is ready.
    fn erase(&mut self, from: u32, to: u32) -> Result<(), F::Error> {
        let sector = (from / Self::SECTOR) as u8;
        if self.spare_ready && self.written.is_some_and(|(written, _)| written != sector) {
            return Ok(());
        }
        self.step(FlashWork::EraseNow, |flash| flash.erase(from, to))
    }

    /// Waits before every page until the meter does not answer.
    fn write(&mut self, mut offset: u32, mut bytes: &[u8]) -> Result<(), F::Error> {
        self.wrote = true;
        while !bytes.is_empty() {
            let left_in_page = (PAGE - offset % PAGE) as usize;
            let (page, rest) = bytes.split_at(left_in_page.min(bytes.len()));
            let sector = (offset / Self::SECTOR) as u8;
            let end = (offset % Self::SECTOR) as u16 + page.len() as u16;
            self.written = Some(match self.written {
                Some((written, before)) if written == sector => (sector, before.max(end)),
                _ => {
                    self.spare_ready = false;
                    (sector, end)
                }
            });
            self.step(FlashWork::Page, |flash| flash.write(offset, page))?;
            offset += page.len() as u32;
            bytes = rest;
        }
        Ok(())
    }
}

/// A journal owns its sectors, or borrows them when the main loop cannot reach
/// into the journal for [`Sectors::prepare`].
macro_rules! nor_flash {
    ($sectors:ty) => {
        impl<F: ErrorType, M> ErrorType for $sectors {
            type Error = F::Error;
        }

        impl<F: ReadNorFlash, M> ReadNorFlash for $sectors {
            const READ_SIZE: usize = F::READ_SIZE;

            fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), F::Error> {
                self.0.borrow_mut().flash.read(offset, bytes)
            }

            fn capacity(&self) -> usize {
                self.0.borrow().flash.capacity()
            }
        }

        impl<F: NorFlash, M: Moments> NorFlash for $sectors {
            const WRITE_SIZE: usize = F::WRITE_SIZE;
            const ERASE_SIZE: usize = F::ERASE_SIZE;

            fn erase(&mut self, from: u32, to: u32) -> Result<(), F::Error> {
                self.0.borrow_mut().erase(from, to)
            }

            fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), F::Error> {
                self.0.borrow_mut().write(offset, bytes)
            }
        }
    };
}

nor_flash!(Sectors<F, M>);
nor_flash!(&Sectors<F, M>);
