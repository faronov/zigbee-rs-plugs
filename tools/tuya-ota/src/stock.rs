//! The stock firmware 1.0.14, its own code from a dump.
//!
//! Only its OTA and flash functions run. Everything they call beyond that, such
//! as timers, the task queue and Zigbee, does nothing.

use crate::chip::{Chip, RAM, Stop, Supply};
use crate::file::{IMAGE_TYPE, MANUFACTURER, OVERHEAD, check_stock_image, image_length};
use crate::flash::{Flash, SIZE};
use crate::{APP, STAGING};

/// The version that 1.0.14 reports: 2 bits major, 2 bits minor, 4 bits patch.
pub const VERSION: u32 = 0x4E;
const LENGTH: usize = 309_892;
/// The start of the image that the bootloader leaves in the RAM.
const RAM_CODE: usize = 0x1A00;

// Functions of 1.0.14.
const ON_OFFER: u32 = 0x2_76E0;
const ON_BLOCK: u32 = 0x2_6C2C;
const ACTIVATE: u32 = 0x2_66D0;
const SUPPLY_MV: u32 = 0x1_EF1C;
const ALLOCATE: u32 = 0x2_9A00;
const COMPARE: u32 = 0x2_5828;
/// What runs for real: flash access and lock, block parser, copy, CRC.
const REAL: [core::ops::Range<u32>; 9] = [
    0..RAM_CODE as u32,
    0x1_F5D8..0x1_F5F0,
    0x1_F774..0x1_F7C0,
    0x2_4444..0x2_4598,
    0x2_58DC..0x2_5960,
    ACTIVATE..0x2_6764,
    ON_BLOCK..0x2_7164,
    ON_OFFER..0x2_7DA0,
    0x2_7E40..0x2_7EA0,
];

// Its variables.
const CONTEXT: u32 = 0x84_A744;
const CLIENT_STATE: u32 = 0x84_59E8;
const PROGRESS: u32 = 0x84_59EC;
const FILE_IS_COMPLETE: u32 = 0x84_2EF8;
/// Free RAM for what the rest of the firmware would have set up.
const SCRATCH: u32 = RAM + 0xE000;

/// A 1 MiB dump that runs stock 1.0.14.
pub fn check_dump(dump: &[u8]) -> Result<(), String> {
    if dump.len() != SIZE {
        return Err("not a 1 MiB dump".into());
    }
    let app = &dump[APP as usize..];
    if image_length(app)? != LENGTH {
        return Err("the dump does not run stock 1.0.14".into());
    }
    check_stock_image(&app[..LENGTH])
}

pub fn image(dump: &[u8]) -> &[u8] {
    &dump[APP as usize..APP as usize + LENGTH]
}

/// Where its start-up code ends.
const MAIN: u32 = 0x1_CA98;

/// How a life of the plug ended, from power-up on.
#[derive(Debug, PartialEq, Eq)]
pub enum Life {
    /// The stock firmware runs.
    Stock,
    Stopped(Stop),
}

/// Power up and let everything run: bootloader, then what it starts. Restarts
/// are followed. `watch` sees the chip after each of them.
pub fn live(flash: &mut Flash, seed: u32, supply: Supply, watch: &mut dyn FnMut(&Chip)) -> Life {
    for restart in 0..8 {
        let mut chip = Chip::new(flash, seed + restart);
        chip.supply = supply;
        chip.power_up();
        let mut stop = chip.run(400_000_000, &|_| None);
        if stop == Stop::RestartInRam {
            chip.restart_in_ram();
            chip.stop_at = Some(MAIN);
            stop = chip.run(400_000_000, &|_| None);
        }
        watch(&chip);
        match stop {
            Stop::Reached => return Life::Stock,
            Stop::Restart | Stop::Watchdog => {}
            stop => return Life::Stopped(stop),
        }
    }
    Life::Stopped(Stop::Endless)
}

/// The bootloader alone: power up, and run until it starts an application.
///
/// `Stop::RestartInRam` means that the first `0x5000` bytes at `0x8000` are in
/// the RAM and about to run.
pub fn power_up(flash: &mut Flash, seed: u32) -> Stop {
    let mut chip = Chip::new(flash, seed);
    chip.power_up();
    chip.run(120_000_000, &|_| None)
}

fn hook(at: u32) -> Option<u32> {
    match at {
        // The rest of the firmware is told, or asked, nothing.
        ALLOCATE => Some(SCRATCH + 0x100),
        SUPPLY_MV => Some(3_300),
        COMPARE => Some(1),
        _ if at < 0x80_0000 && !REAL.iter().any(|range| range.contains(&at)) => Some(0),
        _ => None,
    }
}

/// Offer `file` to the stock client as `version` and deliver it in blocks. If
/// it takes the file, it stages it, activates it and restarts the chip.
///
/// `Stop::Restart` is success. `Stop::Returned` means that it refused.
pub fn download(flash: &mut Flash, file: &[u8], version: u32) -> Stop {
    let mut chip = Chip::new(flash, 1);
    chip.ram.fill(0);
    let code = APP as usize..APP as usize + RAM_CODE;
    let ram_code = chip.flash.bytes[code].to_vec();
    chip.put(RAM, &ram_code);
    chip.set_ram_code(RAM_CODE);

    // Endpoint 1, and the identity the firmware answers queries with.
    chip.put(SCRATCH + 4, &[1]);
    let mut identity = [0; 12];
    identity[..4].copy_from_slice(&VERSION.to_le_bytes());
    identity[10..12].copy_from_slice(&MANUFACTURER.to_le_bytes());
    identity[8..10].copy_from_slice(&IMAGE_TYPE.to_le_bytes());
    chip.put(SCRATCH + 0x20, &identity);
    chip.put(CONTEXT, &SCRATCH.to_le_bytes());
    chip.put(PROGRESS, &(SCRATCH + 0x80).to_le_bytes());
    chip.put(CONTEXT + 4, &(SCRATCH + 0x20).to_le_bytes());

    // Query Next Image Response, from endpoint 1.
    chip.put(SCRATCH + 0x40, &[0, 0, 0, 0, 0, 0, 1, 1, 1]);
    let mut offer = vec![0];
    offer.extend_from_slice(&MANUFACTURER.to_le_bytes());
    offer.extend_from_slice(&IMAGE_TYPE.to_le_bytes());
    offer.extend_from_slice(&version.to_le_bytes());
    offer.extend_from_slice(&(file.len() as u32).to_le_bytes());
    chip.put(SCRATCH + 0x60, &offer);
    let stop = chip.call(ON_OFFER, &[SCRATCH + 0x40, 2, SCRATCH + 0x60], &hook);
    let accepted = chip.ram_at(CLIENT_STATE, 1)[0] == 1;
    if !accepted || !matches!(stop, Stop::Returned(_)) {
        return stop;
    }

    for block in file.chunks(48) {
        chip.put(SCRATCH + 0x200, block);
        let stop = chip.call(ON_BLOCK, &[block.len() as u32, SCRATCH + 0x200], &hook);
        if stop != Stop::Returned(0) {
            return stop;
        }
    }
    if chip.ram_at(CLIENT_STATE, 1)[0] != 2 {
        return Stop::Returned(0);
    }
    chip.put(FILE_IS_COMPLETE, &[1]);
    chip.call(ACTIVATE, &[], &hook)
}

/// Whether the staging area holds the payload of `file`.
pub fn is_staged(flash: &Flash, file: &[u8]) -> bool {
    let payload = &file[OVERHEAD..];
    flash.bytes[STAGING as usize..][..payload.len()] == *payload
}
