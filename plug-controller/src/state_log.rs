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
//! What the flash holds decides, not what a driver call returned. Every program
//! operation is read back. If that fails, the next call reads first and never
//! programs the same word twice.
//!
//! An append cannot lose a withdrawal either: until the new slot verifies, the
//! old one with its cleared fields stays the newest. Afterwards the old slot is
//! marked as replaced. If the newest slot is lost later, that mark tells it
//! apart from a true last state.
//!
//! # Energy
//!
//! A record holds the exact energy. After it, every further
//! [`ENERGY_STEP_UWH`] clears one bit in the slots that follow, so one sector
//! counts almost 290 kWh and a power cut costs at most one step. The next record
//! goes behind these slots.
//!
//! # Erasing
//!
//! An erase stops everything for up to 0.8 s, so it never happens inside
//! [`store`](StateLog::store). [`StateLog::make_room`] erases the sector that is
//! not in use, at a time its caller chooses. Until then a full log refuses new
//! records. Withdrawing always works.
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

/// 10 Wh.
pub const ENERGY_STEP_UWH: u64 = 10_000_000;
/// First word of a slot that counts energy. No sequence number gets that far.
const TALLY: [u8; FIELD] = [0x0F, 0xF0, 0x5A, 0xA5];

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

    /// Whether a restart closes the relay, given its stored state. `Unsettled`
    /// never does, whatever the setting.
    const fn closes(self, relay: StoredRelay) -> bool {
        match self {
            Self::Off => false,
            Self::On => !matches!(relay, StoredRelay::Unsettled),
            Self::Toggle => matches!(relay, StoredRelay::Open),
            Self::Previous => matches!(relay, StoredRelay::Closed),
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

    /// Whether the next power-on closes the relay.
    pub const fn restores(&self) -> bool {
        self.fault.is_none() && self.start_up.closes(self.relay)
    }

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
    /// A slot that was programmed and could not be read back yet. It may hold
    /// the newest record.
    unread: Option<u32>,
    sequence: u32,
    /// The newest record, with the energy counted since.
    state: PlugState,
    /// Energy steps behind the newest record.
    marks: u16,
    /// The sector without the newest record was erased in this run and not
    /// written since.
    room: bool,
    /// The sector in use takes no more records.
    full: bool,
}

impl<F: NorFlash> StateLog<F> {
    const SLOTS: u32 = (F::ERASE_SIZE / SLOT) as u32;
    /// Bytes that are programmed for one mark, or for eight if single bytes can
    /// be programmed again to clear more bits.
    const UNIT: usize = F::WRITE_SIZE;
    const MARKS_PER_UNIT: u16 = if F::WRITE_SIZE == 1 { 8 } else { 1 };
    const MARKS_PER_SLOT: u16 = ((SLOT - FIELD) / Self::UNIT) as u16 * Self::MARKS_PER_UNIT;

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
            unread: None,
            sequence: 0,
            state: PlugState::NEW,
            marks: 0,
            room: false,
            full: false,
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
                log.state = if slot.replaced {
                    // Its successor was stored and cannot be read any more.
                    PlugState {
                        energy_uwh: slot.state.energy_uwh,
                        ..PlugState::LOST
                    }
                } else {
                    slot.state
                };
                log.marks = log.count_marks(index)?;
                log.state.energy_uwh += u64::from(log.marks) * ENERGY_STEP_UWH;
            }
            None if blank => {}
            None => log.state = PlugState::LOST,
        }
        // Finish an append that was cut before this last step.
        if let Some((index, _)) = before {
            log.mark_replaced(index);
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

    /// Append `state` and verify it. `false` if there is no room for it.
    pub fn store(&mut self, state: PlugState) -> Result<bool, StorageError> {
        self.read_back()?;
        let sequence = self.sequence.checked_add(1).ok_or(StorageError)?;
        let Some(index) = self.free_slot()? else {
            return Ok(false);
        };
        self.unread = Some(index);
        self.program(index * SLOT as u32, &state.encode(sequence))?;
        self.read_back()?;
        if self.newest == Some(index) && self.state == state {
            Ok(true)
        } else {
            Err(StorageError)
        }
    }

    /// Count one [`ENERGY_STEP_UWH`]. `false` if this sector has no space for
    /// it: then a record has to bring the energy.
    pub fn count_energy(&mut self) -> Result<bool, StorageError> {
        self.read_back()?;
        let Some(newest) = self.newest else {
            return Ok(false);
        };
        let slot = newest + 1 + u32::from(self.marks / Self::MARKS_PER_SLOT);
        let mark = self.marks % Self::MARKS_PER_SLOT;
        let start = slot * SLOT as u32;
        if mark == 0 {
            if slot / Self::SLOTS != newest / Self::SLOTS {
                return Ok(false);
            }
            let bytes = self.read(slot)?;
            if bytes == [ERASED; SLOT] {
                self.program(start, &TALLY)?;
            } else if bytes[..FIELD] != TALLY || bytes[FIELD..] != [ERASED; SLOT - FIELD] {
                return Ok(false);
            }
        }
        let unit = usize::from(mark / Self::MARKS_PER_UNIT);
        let cleared = if Self::MARKS_PER_UNIT == 1 {
            0
        } else {
            ERASED << (mark % Self::MARKS_PER_UNIT) << 1
        };
        let offset = start + (FIELD + unit * Self::UNIT) as u32;
        self.program(offset, &[cleared; FIELD][..Self::UNIT])?;
        self.marks += 1;
        self.state.energy_uwh += ENERGY_STEP_UWH;
        Ok(true)
    }

    /// The marks behind the record in slot `newest`.
    fn count_marks(&mut self, newest: u32) -> Result<u16, StorageError> {
        let end = (newest / Self::SLOTS + 1) * Self::SLOTS;
        let mut marks = 0;
        for slot in newest + 1..end {
            let bytes = self.read(slot)?;
            if bytes[..FIELD] != TALLY {
                break;
            }
            let in_slot: u32 = bytes[FIELD..]
                .chunks(Self::UNIT)
                .map(|unit| match Self::MARKS_PER_UNIT {
                    1 => u32::from(unit.iter().any(|byte| *byte != ERASED)),
                    _ => unit[0].count_zeros(),
                })
                .sum();
            marks += in_slot as u16;
            if in_slot < u32::from(Self::MARKS_PER_SLOT) {
                break;
            }
        }
        Ok(marks)
    }

    /// Whether the other sector is erased and waits for records.
    pub const fn has_room(&self) -> bool {
        self.room
    }

    /// At least three quarters of the sector in use are full, or it takes no
    /// more records.
    pub const fn is_almost_full(&self) -> bool {
        match self.newest {
            Some(newest) if !self.full => {
                let used =
                    newest % Self::SLOTS + 1 + self.marks.div_ceil(Self::MARKS_PER_SLOT) as u32;
                used * 4 >= Self::SLOTS * 3
            }
            _ => true,
        }
    }

    /// Erase the sector that does not hold the newest record. The caller knows
    /// that everything may stand still for that long.
    pub fn make_room(&mut self) -> Result<(), StorageError> {
        self.read_back()?;
        let sector = self.newest.map_or(0, |newest| 1 - newest / Self::SLOTS);
        self.room = false;
        self.erase(sector)?;
        self.room = true;
        Ok(())
    }

    /// Find out what the last append left in its slot. Nothing else may happen
    /// before: a withdrawal must reach the record that a restart would find.
    pub(crate) fn read_back(&mut self) -> Result<(), StorageError> {
        if let Some(old) = self.adopt()? {
            self.mark_replaced(old);
        }
        Ok(())
    }

    /// Take over the unread slot if its record is whole. Returns the slot that
    /// was the newest before.
    ///
    /// Out of line: the interrupt's stack holds the slot only while this runs,
    /// not during the program operation that follows.
    #[inline(never)]
    fn adopt(&mut self) -> Result<Option<u32>, StorageError> {
        let Some(index) = self.unread else {
            return Ok(None);
        };
        let bytes = self.read(index)?;
        self.unread = None;
        // Used up, also by a record that is not whole.
        self.sequence += 1;
        Ok(Slot::decode(&bytes).and_then(|slot| {
            self.state = slot.state;
            self.marks = 0;
            self.newest.replace(index)
        }))
    }

    /// The stored relay state is no longer true.
    pub fn withdraw_relay(&mut self) -> Result<(), StorageError> {
        self.read_back()?;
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
        self.read_back()?;
        // A stored fault keeps the relay open, whatever the record says.
        if self.state.fault.is_some() {
            return Ok(());
        }
        if let Some(index) = self.newest {
            let code = fault as u8;
            self.clear_bits(index, FAULT, [code, !code, 0, 0])?;
        }
        self.state.relay = StoredRelay::Unsettled;
        self.state.fault = Some(fault);
        Ok(())
    }

    /// A failure is left to the next start, which repeats this. The mark only
    /// matters if the newest record is damaged as well.
    fn mark_replaced(&mut self, index: u32) {
        let _ = self.clear_bits(index, REPLACED, [0; FIELD]);
    }

    /// The slot after the newest record and its marks, or the first of the
    /// other sector if that is ready.
    fn free_slot(&mut self) -> Result<Option<u32>, StorageError> {
        let mut other = 0;
        if let Some(newest) = self.newest {
            let sector = newest / Self::SLOTS;
            let next = newest + 1 + u32::from(self.marks.div_ceil(Self::MARKS_PER_SLOT));
            // A slot that a power cut left half written ends its sector.
            if next / Self::SLOTS == sector && self.read(next)? == [ERASED; SLOT] {
                return Ok(Some(next));
            }
            other = 1 - sector;
        }
        // The next record starts a new sector, or there is no room for it.
        self.full = !self.room;
        Ok(core::mem::replace(&mut self.room, false).then_some(other * Self::SLOTS))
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

    /// Any cleared bit counts, also one from an attempt that failed. So this
    /// reads first, and programs a word only while it is erased.
    fn clear_bits(
        &mut self,
        index: u32,
        field: u32,
        value: [u8; FIELD],
    ) -> Result<(), StorageError> {
        let offset = index * SLOT as u32 + field;
        if self.is_erased(offset)? {
            self.program(offset, &value)?;
            if self.is_erased(offset)? {
                return Err(StorageError);
            }
        }
        Ok(())
    }

    fn is_erased(&mut self, offset: u32) -> Result<bool, StorageError> {
        let mut stored = [0; FIELD];
        self.flash
            .read(offset, &mut stored)
            .map_err(|_| StorageError)?;
        Ok(stored == [ERASED; FIELD])
    }
}
