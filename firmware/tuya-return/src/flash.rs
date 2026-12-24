//! Flash access, limited to what the way back needs.

use tlsr8258_hal::{flash, mmio};

use crate::known;

pub const SECTOR: u32 = flash::SECTOR_SIZE;
pub const PAGE: u32 = flash::PAGE_SIZE as u32;

const DATA: u32 = mmio::REG_BASE + 0x0C;
const CONTROL: u32 = mmio::REG_BASE + 0x0D;
const BUSY: u8 = 1 << 4;
const WRITE_ENABLE: u8 = 0x06;
const WRITE_STATUS: u8 = 0x01;
const READ_STATUS: u8 = 0x05;
/// Write-lock bits of the status register.
const LOCKED: u8 = 0b0001_1100;

/// The application area, and the bootloader's marker. Nothing else is ever
/// written, whatever a caller asks for.
fn may_write(at: u32) -> bool {
    (known::APP..known::APP + known::STOCK_LENGTH.next_multiple_of(SECTOR)).contains(&at)
        || (known::MARKER..known::MARKER + SECTOR).contains(&at)
}

pub fn read(at: u32, into: &mut [u8]) -> bool {
    flash::read_bytes(at, into)
}

/// Whether the flash holds `expected(offset)` for `length` bytes from `at`.
fn holds(at: u32, length: u32, expected: impl Fn(usize) -> u8) -> bool {
    let mut chunk = [0; 32];
    (0..length).step_by(chunk.len()).all(|offset| {
        let chunk = &mut chunk[..(length - offset).min(32) as usize];
        read(at + offset, chunk)
            && chunk
                .iter()
                .enumerate()
                .all(|(index, byte)| *byte == expected(offset as usize + index))
    })
}

pub fn erase_and_check(at: u32) -> bool {
    // SAFETY: `may_write` limits this to sectors that this image owns. It runs
    // from RAM.
    may_write(at) && unsafe { flash::erase_sector(at) }.is_ok() && holds(at, SECTOR, |_| 0xFF)
}

/// `data` does not cross a page.
pub fn program_and_check(at: u32, data: &[u8]) -> bool {
    // The HAL only takes data at a RAM address. Constants of this image have
    // others, although they are in the RAM too.
    let mut page = [0; PAGE as usize];
    let Some(page) = page.get_mut(..data.len()) else {
        return false;
    };
    page.copy_from_slice(data);
    // SAFETY: as in `erase_and_check`.
    may_write(at)
        && unsafe { flash::program(at, page) }.is_ok()
        && holds(at, page.len() as u32, |index| page[index])
}

fn transfer(bytes: &[u8]) -> u8 {
    let wait = || {
        // SAFETY: the flash controller's registers; interrupts are never on,
        // and no code is fetched from flash.
        while unsafe { mmio::r8(CONTROL) } & BUSY != 0 {}
    };
    // SAFETY: as above.
    unsafe {
        mmio::w8(CONTROL, 0);
        for byte in bytes {
            mmio::w8(DATA, *byte);
            wait();
        }
        let answer = mmio::r8(DATA);
        mmio::w8(CONTROL, 1);
        answer
    }
}

fn status() -> u8 {
    transfer(&[READ_STATUS, 0])
}

fn write_status(value: u8) {
    transfer(&[WRITE_ENABLE]);
    transfer(&[WRITE_STATUS, value]);
    // The watchdog ends this if the chip never gets ready.
    while status() & 1 != 0 {}
}

/// The stock firmware locks the flash while it runs and unlocks it for the
/// bootloader. The HAL does not know that lock.
pub fn unlock() -> bool {
    if status() & LOCKED != 0 {
        write_status(0);
    }
    status() & LOCKED == 0
}

/// Lock all of it again, as the stock firmware does.
pub fn lock() {
    write_status(status() | LOCKED);
}
