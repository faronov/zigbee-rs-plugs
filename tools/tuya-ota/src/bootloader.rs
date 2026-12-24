//! What the stock bootloader does, for tests without a dump.
//!
//! `tests/real_dump.rs` compares this with the real code, step by step.
//!
//! It copies from the address in the marker to `0x8000`. There is no second
//! slot and no trial. Only the erasing starts over after a power cut.
//!
//! A cut while it copies leaves state 3 in the marker. The next start goes
//! straight to the copying, with a first page and a length that nobody has set.
//! They lie in the part of the RAM that is loaded from the blank flash behind
//! the bootloader, so both are all ones: the copy never ends.

use crate::flash::{Flash, PAGE, PowerCut, SECTOR, SIZE};
use crate::{APP, MARKER};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The image at `0x8000` runs.
    Starts,
    /// Nothing to start: it jumps into nowhere.
    Dead,
    /// The copy goes on over the whole flash, without end.
    RunsAway,
}

fn word(flash: &Flash, at: u32) -> u32 {
    u32::from_le_bytes([0, 1, 2, 3].map(|index| flash.bytes[flash.index(at + index)]))
}

fn page_at(flash: &Flash, at: u32) -> [u8; PAGE] {
    core::array::from_fn(|index| flash.bytes[flash.index(at + index as u32)])
}

/// The model gives up on an endless copy after this many bytes.
pub const ENDLESS: u32 = 2 * SIZE as u32;

pub fn run(flash: &mut Flash) -> Result<Outcome, PowerCut> {
    let mut page = [0xFF; PAGE];
    let mut length = u32::MAX;
    let source = word(flash, MARKER + 4);
    let state = flash.bytes[flash.index(MARKER + 8)];
    let valid = source != u32::MAX && word(flash, MARKER) == source.wrapping_add(state.into());
    let mut state = if valid { state } else { 0 };
    let set_marker = |flash: &mut Flash, state: u8| {
        flash.erase(MARKER)?;
        let mut marker = [0; 12];
        marker[..4].copy_from_slice(&(source + u32::from(state)).to_le_bytes());
        marker[4..8].copy_from_slice(&source.to_le_bytes());
        marker[8] = state;
        flash.program(MARKER, &marker)
    };
    loop {
        state = match state {
            1 => {
                page = page_at(flash, source);
                if page == [0xFF; PAGE] {
                    0
                } else {
                    let stated = u32::from_le_bytes([0, 1, 2, 3].map(|i| page[0x18 + i]));
                    length = stated.div_ceil(PAGE as u32) * PAGE as u32;
                    2
                }
            }
            2 => {
                for sector in 0..length.div_ceil(SECTOR as u32) {
                    flash.erase(APP + sector * SECTOR as u32)?;
                }
                3
            }
            3 => {
                set_marker(flash, 3)?;
                flash.program(APP, &page)?;
                for offset in (PAGE as u32..length).step_by(PAGE) {
                    if offset > ENDLESS {
                        return Ok(Outcome::RunsAway);
                    }
                    page = page_at(flash, source.wrapping_add(offset));
                    flash.program(APP + offset, &page)?;
                }
                4
            }
            4 => {
                set_marker(flash, 4)?;
                0
            }
            _ => {
                let alive = flash.bytes[APP as usize + 8] == b'K';
                return Ok(if alive {
                    Outcome::Starts
                } else {
                    Outcome::Dead
                });
            }
        };
    }
}
