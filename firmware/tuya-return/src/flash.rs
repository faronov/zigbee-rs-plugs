//! Flash access, limited to what the way back needs.

use tlsr8258_hal::{flash, mmio, timer};

use crate::known;

pub const SECTOR: u32 = flash::SECTOR_SIZE;
pub const PAGE: u32 = flash::PAGE_SIZE as u32;

const DATA: u32 = mmio::REG_BASE + 0x0C;
const CONTROL: u32 = mmio::REG_BASE + 0x0D;
const BUSY: u8 = 1 << 4;
const WRITE_ENABLE: u8 = 0x06;
const WRITE_STATUS: u8 = 0x01;
const READ_STATUS: u8 = 0x05;
const PROGRAM_PAGE: u8 = 0x02;
const ERASE_SECTOR: u8 = 0x20;
/// Bit of the status register: still writing.
const WRITING: u8 = 1;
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

/// Erase and program are done here, not by the HAL: that one refuses the chips
/// of one maker unless it may measure the supply itself.
pub fn erase_and_check(at: u32) -> bool {
    if !may_write(at) {
        return false;
    }
    write(ERASE_SECTOR, at, &[]);
    holds(at, SECTOR, |_| 0xFF)
}

/// `data` does not cross a page.
pub fn program_and_check(at: u32, data: &[u8]) -> bool {
    if !may_write(at) || at % PAGE + data.len() as u32 > PAGE {
        return false;
    }
    write(PROGRAM_PAGE, at, data);
    holds(at, data.len() as u32, |index| data[index])
}

fn write(command: u8, at: u32, data: &[u8]) {
    let [_, high, middle, low] = at.to_be_bytes();
    transfer(&[WRITE_ENABLE], &[]);
    transfer(&[command, high, middle, low], data);
    wait_until_written();
}

/// The watchdog ends this if the chip never gets ready.
fn wait_until_written() {
    timer::sleep_ticks(timer::us(100));
    while status() & WRITING != 0 {}
}

fn transfer(command: &[u8], data: &[u8]) -> u8 {
    let wait = || {
        // SAFETY: the flash controller's registers; interrupts are never on,
        // and no code is fetched from flash.
        while unsafe { mmio::r8(CONTROL) } & BUSY != 0 {}
    };
    // SAFETY: as above.
    unsafe {
        mmio::w8(CONTROL, 0);
        for byte in command.iter().chain(data) {
            mmio::w8(DATA, *byte);
            wait();
        }
        let answer = mmio::r8(DATA);
        mmio::w8(CONTROL, 1);
        answer
    }
}

fn status() -> u8 {
    transfer(&[READ_STATUS, 0], &[])
}

fn write_status(value: u8) {
    transfer(&[WRITE_ENABLE], &[]);
    transfer(&[WRITE_STATUS, value], &[]);
    wait_until_written();
}

pub fn is_unlocked() -> bool {
    status() & LOCKED == 0
}

/// The stock firmware locks the flash while it runs and unlocks it for the
/// bootloader, so normally there is nothing to do. Other bits stay.
#[must_use]
pub fn unlock_and_check() -> bool {
    write_status(status() & !LOCKED);
    is_unlocked()
}

/// Lock all of it. Stock locks somewhat less, and sets that at its next write.
#[must_use]
pub fn lock_and_check() -> bool {
    write_status(status() | LOCKED);
    status() & LOCKED == LOCKED
}
