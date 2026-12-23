//! What the plug stores: relay state, fault, start-up setting, energy.
//!
//! Two flash sectors hold a row of 32-byte slots. The main loop appends a new
//! slot for every change. The control interrupt never appends. It can only
//! *withdraw* what the newest slot says, by clearing bits in fields that were
//! left erased for this:
//!
//! - `gone`: the stored relay state is no longer true;
//! - `fault`: why the relay must stay open, readable or not.
//!
//! Clearing a bit is one short program operation, and any cleared bit counts.
//! So a trip is durable within one interrupt, in any order of events, and a
//! power cut in the middle of it can only leave more inhibited, not less.
//!
//! An append cannot lose a withdrawal either: until the new slot verifies, the
//! old one with its cleared fields stays the newest. Afterwards the old slot is
//! marked as replaced. If the newest slot is lost later, that mark tells it
//! apart from a true last state.
//!
//! | Offset | Content |
//! |---|---|
//! | 0 | sequence |
//! | 4 | relay, fault, watchdog resets, start-up setting |
//! | 8 | energy in uWh |
//! | 16 | CRC-32 of the above |
//! | 20 | replaced, `gone`, `fault`: four bytes each, erased until needed |

use embedded_storage::nor_flash::NorFlash;
use zigbee_plug_core::{Fault, crc32};

const SLOT: usize = 32;
const RECORD: usize = 20;
const REPLACED: u32 = 20;
const GONE: u32 = 24;
const FAULT: u32 = 28;
const FIELD: usize = 4;
const ERASED: u8 = 0xFF;

/// The flash cannot be read or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageError;

/// The relay as a restart may see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StoredRelay {
    Open = 1,
    /// Was closed, settled and without trouble: a restart may close it again.
    Closed = 2,
    /// Anything else, for example closed for a limited time.
    Unsettled = 3,
}

/// `StartUpOnOff` (ZCL OnOff 0x4003).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StartUp {
    Off = 0x00,
    On = 0x01,
    Toggle = 0x02,
    Previous = 0xFF,
}

impl StartUp {
    /// An unknown value is `Off`.
    pub const fn from_attribute(value: u8) -> Self {
        match value {
            0x01 => Self::On,
            0x02 => Self::Toggle,
            0xFF => Self::Previous,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlugState {
    pub relay: StoredRelay,
    pub fault: Option<Fault>,
    /// Watchdog resets since the last hour of healthy running.
    pub watchdog_resets: u8,
    pub start_up: StartUp,
    pub energy_uwh: u64,
}

impl PlugState {
    /// A plug that never stored anything.
    pub const NEW: Self = Self {
        relay: StoredRelay::Open,
        fault: None,
        watchdog_resets: 0,
        start_up: StartUp::Previous,
        energy_uwh: 0,
    };
    /// Something was stored, and it is lost.
    const LOST: Self = Self {
        relay: StoredRelay::Unsettled,
        fault: Some(Fault::Storage),
        watchdog_resets: 0,
        start_up: StartUp::Off,
        energy_uwh: 0,
    };

    fn encode(self, sequence: u32) -> [u8; RECORD] {
        let mut bytes = [0; RECORD];
        bytes[..4].copy_from_slice(&sequence.to_le_bytes());
        bytes[4] = self.relay as u8;
        bytes[5] = fault_code(self.fault);
        bytes[6] = self.watchdog_resets;
        bytes[7] = self.start_up as u8;
        bytes[8..16].copy_from_slice(&self.energy_uwh.to_le_bytes());
        let crc = crc32(&bytes[..16]);
        bytes[16..].copy_from_slice(&crc.to_le_bytes());
        bytes
    }
}

const fn fault_code(fault: Option<Fault>) -> u8 {
    match fault {
        Some(fault) => fault as u8,
        None => 0,
    }
}

#[derive(Clone, Copy)]
struct Slot {
    sequence: u32,
    state: PlugState,
    replaced: bool,
}

impl Slot {
    /// `None` unless the record is whole.
    fn decode(bytes: &[u8; SLOT]) -> Option<Self> {
        let word = |at: usize| [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        if crc32(&bytes[..16]) != u32::from_le_bytes(word(16)) {
            return None;
        }
        let touched = |at: u32| word(at as usize) != [ERASED; FIELD];
        let relay = match bytes[4] {
            1 => StoredRelay::Open,
            2 => StoredRelay::Closed,
            _ => StoredRelay::Unsettled,
        };
        let stored_fault = match bytes[5] {
            0 => None,
            code => Some(Fault::from_code(code).unwrap_or(Fault::Storage)),
        };
        let [code, inverse, ..] = word(FAULT as usize);
        let fault = if stored_fault.is_some() || !touched(FAULT) {
            stored_fault
        } else if code == !inverse {
            Some(Fault::from_code(code).unwrap_or(Fault::Storage))
        } else {
            Some(Fault::Storage)
        };
        let [e0, e1, e2, e3] = word(8);
        let [e4, e5, e6, e7] = word(12);
        Some(Self {
            sequence: u32::from_le_bytes(word(0)),
            state: PlugState {
                relay: if touched(GONE) || touched(FAULT) {
                    StoredRelay::Unsettled
                } else {
                    relay
                },
                fault,
                watchdog_resets: bytes[6],
                start_up: StartUp::from_attribute(bytes[7]),
                energy_uwh: u64::from_le_bytes([e0, e1, e2, e3, e4, e5, e6, e7]),
            },
            replaced: touched(REPLACED),
        })
    }
}

/// The two sectors, and the newest state in RAM.
pub struct StateLog<F> {
    flash: F,
    /// Slot index of the newest record, over both sectors.
    newest: Option<u32>,
    /// The newest record is marked as replaced: its successor is lost.
    replaced: bool,
    sequence: u32,
    state: PlugState,
}

impl<F: NorFlash> StateLog<F> {
    const SLOTS: u32 = (F::ERASE_SIZE / SLOT) as u32;

    /// Read the stored state. `flash` is a partition of two sectors.
    ///
    /// Erased sectors are a new plug. Sectors that hold something, but no
    /// newest record, are a lost state: see [`Fault::Storage`].
    pub fn open(flash: F) -> Result<Self, StorageError> {
        const {
            assert!(FIELD.is_multiple_of(F::WRITE_SIZE) && F::READ_SIZE <= FIELD);
            assert!(F::ERASE_SIZE.is_multiple_of(SLOT));
        }
        let mut log = Self {
            flash,
            newest: None,
            replaced: false,
            sequence: 0,
            state: PlugState::NEW,
        };
        let mut found: Option<(u32, Slot)> = None;
        let mut before: Option<(u32, Slot)> = None;
        let mut blank = true;
        for index in 0..2 * Self::SLOTS {
            let bytes = log.read(index)?;
            if bytes == [ERASED; SLOT] {
                continue;
            }
            blank = false;
            let Some(slot) = Slot::decode(&bytes) else {
                continue;
            };
            if found.is_none_or(|(_, newest)| slot.sequence > newest.sequence) {
                before = found.replace((index, slot));
            } else if before.is_none_or(|(_, older)| slot.sequence > older.sequence) {
                before = Some((index, slot));
            }
        }
        match found {
            Some((index, slot)) => {
                log.newest = Some(index);
                log.sequence = slot.sequence;
                log.replaced = slot.replaced;
                log.state = if slot.replaced {
                    // Its successor was stored and cannot be read any more.
                    PlugState {
                        energy_uwh: slot.state.energy_uwh,
                        ..PlugState::LOST
                    }
                } else {
                    slot.state
                };
            }
            None if blank => {}
            None => log.state = PlugState::LOST,
        }
        // Finish an append that was cut before this last step.
        if let Some((index, slot)) = before
            && !slot.replaced
        {
            log.clear_bits(index, REPLACED, [0; FIELD])?;
        }
        Ok(log)
    }

    pub const fn state(&self) -> &PlugState {
        &self.state
    }

    /// Whether anything was ever stored that can be read.
    pub const fn is_written(&self) -> bool {
        self.newest.is_some()
    }

    /// Append `state` and verify it.
    pub fn store(&mut self, state: PlugState) -> Result<(), StorageError> {
        let sequence = self.sequence.checked_add(1).ok_or(StorageError)?;
        let record = state.encode(sequence);
        let index = self.free_slot()?;
        if self.program(index * SLOT as u32, &record).is_err()
            || self.read(index)?[..RECORD] != record
        {
            return Err(StorageError);
        }
        let old = self.newest.replace(index);
        let already_marked = core::mem::replace(&mut self.replaced, false);
        self.sequence = sequence;
        self.state = state;
        match old {
            Some(old) if !already_marked => self.clear_bits(old, REPLACED, [0; FIELD]),
            _ => Ok(()),
        }
    }

    /// The stored relay state is no longer true.
    pub fn withdraw_relay(&mut self) -> Result<(), StorageError> {
        if let Some(index) = self.newest
            && self.state.relay != StoredRelay::Unsettled
        {
            self.clear_bits(index, GONE, [0; FIELD])?;
        }
        self.state.relay = StoredRelay::Unsettled;
        Ok(())
    }

    /// The relay must stay open after a restart. The first fault stays until
    /// the next [`store`](Self::store).
    pub fn inhibit(&mut self, fault: Fault) -> Result<(), StorageError> {
        if self.state.fault.is_none()
            && let Some(index) = self.newest
        {
            let code = fault as u8;
            self.clear_bits(index, FAULT, [code, !code, 0, 0])?;
        }
        self.state.relay = StoredRelay::Unsettled;
        self.state.fault.get_or_insert(fault);
        Ok(())
    }

    /// The slot after the newest, or the first of the other sector, erased.
    fn free_slot(&mut self) -> Result<u32, StorageError> {
        let Some(newest) = self.newest else {
            self.erase(0)?;
            return Ok(0);
        };
        let sector = newest / Self::SLOTS;
        let next = newest + 1;
        // A slot that a power cut left half written ends its sector.
        if next / Self::SLOTS == sector && self.read(next)? == [ERASED; SLOT] {
            return Ok(next);
        }
        let other = 1 - sector;
        self.erase(other)?;
        Ok(other * Self::SLOTS)
    }

    fn read(&mut self, index: u32) -> Result<[u8; SLOT], StorageError> {
        let mut bytes = [0; SLOT];
        self.flash
            .read(index * SLOT as u32, &mut bytes)
            .map_err(|_| StorageError)?;
        Ok(bytes)
    }

    fn program(&mut self, offset: u32, bytes: &[u8]) -> Result<(), StorageError> {
        self.flash.write(offset, bytes).map_err(|_| StorageError)
    }

    fn erase(&mut self, sector: u32) -> Result<(), StorageError> {
        let size = F::ERASE_SIZE as u32;
        self.flash
            .erase(sector * size, (sector + 1) * size)
            .map_err(|_| StorageError)
    }

    fn clear_bits(
        &mut self,
        index: u32,
        field: u32,
        value: [u8; FIELD],
    ) -> Result<(), StorageError> {
        let offset = index * SLOT as u32 + field;
        self.program(offset, &value)?;
        let mut stored = [ERASED; FIELD];
        self.flash
            .read(offset, &mut stored)
            .map_err(|_| StorageError)?;
        if stored == [ERASED; FIELD] {
            return Err(StorageError);
        }
        Ok(())
    }
}
