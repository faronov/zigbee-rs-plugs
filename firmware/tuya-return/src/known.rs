//! What this image expects to find, and where.
//!
//! The one plug it is for: `_TZ3000_w0qqde0g` with 1 MiB of flash and stock
//! firmware 1.0.14.

use tlsr8258_hal::flash::{FlashGeometry, detect_geometry};
use tlsr8258_hal::watchdog;

use crate::flash::read;

pub const APP: u32 = 0x8000;
pub const MARKER: u32 = 0xF_7000;

pub const GEOMETRY: FlashGeometry = FlashGeometry::MiB1;
/// Where the stock client staged the stock image that came along.
pub const STOCK_COPY: u32 = 0x7_0000 + 0x1_C000;
/// Stock 1.0.14.
pub const STOCK_LENGTH: u32 = 309_892;
/// CRC-32 of all but the last four bytes. Those hold its complement.
const STOCK_CRC: u32 = 0x1F9B_AD74;

/// Header and text of the pin configuration: LED on PB4, relay on PC2.
const CONFIG: u32 = 0xF_8000;
const CONFIG_LENGTH: u32 = 249;
const CONFIG_CRC: u32 = 0x1C1D_49A3;
const FACTORY_ADDRESS: u32 = 0xF_F000;

/// The board is wired as expected, so its LED may be driven.
pub fn is_expected_plug() -> bool {
    let mut address = [0; 8];
    crc(CONFIG, CONFIG_LENGTH) == Some(CONFIG_CRC)
        && read(FACTORY_ADDRESS, &mut address)
        && address != [0xFF; 8]
        && address != [0; 8]
}

const BOOTLOADER_LENGTH: u32 = 0x6A0C;
const BOOTLOADER_CRC: u32 = 0x846C_F9EC;

/// CRC-32 of a stretch of flash, `None` if it cannot be read.
fn crc(at: u32, length: u32) -> Option<u32> {
    let mut chunk = [0; 256];
    let mut crc = u32::MAX;
    for offset in (0..length).step_by(chunk.len()) {
        let chunk = &mut chunk[..(length - offset).min(256) as usize];
        if !read(at + offset, chunk) {
            return None;
        }
        watchdog::feed();
        for byte in chunk {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = crc >> 1 ^ 0xEDB8_8320 & (crc & 1).wrapping_neg();
            }
        }
    }
    Some(!crc)
}

pub fn is_expected_flash() -> bool {
    detect_geometry() == Ok(GEOMETRY) && crc(0, BOOTLOADER_LENGTH) == Some(BOOTLOADER_CRC)
}

/// The stock image is at `at`, whole.
pub fn is_stock(at: u32) -> bool {
    let mut trailer = [0; 4];
    let Some(crc) = crc(at, STOCK_LENGTH - 4) else {
        return false;
    };
    crc == STOCK_CRC && read(at + STOCK_LENGTH - 4, &mut trailer) && trailer == (!crc).to_le_bytes()
}
