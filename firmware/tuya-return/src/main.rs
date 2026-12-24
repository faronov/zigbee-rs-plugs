//! The first image sent to a stock Tuya plug over the air (`T0`).
//!
//! It answers one question: does an image of ours start behind the stock
//! bootloader, and does the stock firmware come back without opening the plug?
//! It has no radio, relay or meter code. It
//!
//! 1. checks, without writing anything or touching a pin, that this is the one
//!    known plug and that the stock image it brought along is intact;
//! 2. blinks the LED for [`BLINKS`] seconds;
//! 3. copies the stock image back, verifies it, and restarts.
//!
//! Whatever fails ends in a restart by the watchdog and another attempt. The
//! power may fail at any moment: see [`Return`].

#![no_std]
#![no_main]

mod flash;
mod known;

use tlsr8258_hal::adc::Adc;
use tlsr8258_hal::gpio::Pin;
use tlsr8258_hal::{clocks, gpio, mmio, timer, watchdog};
use tlsr8258_rt as _;
use tlsr8258_ts011f_bl0942::{BoardResources, set_led};

/// Seconds of blinking that show that the image runs.
const BLINKS: u32 = 20;
const WATCHDOG_MS: u32 = 4_000;
const CLOCK_MHZ: u32 = timer::TICKS_PER_MS / 1_000;
/// The stock firmware waits for this supply before every write.
const SAFE_SUPPLY_MV: u16 = 2_800;
const RESET_CONTROL: u32 = mmio::REG_BASE + 0x6F;

/// Let the watchdog restart the chip.
fn give_up() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

fn restart() -> ! {
    // SAFETY: the documented reset bit; nothing else is pending.
    unsafe { mmio::w8(RESET_CONTROL, 0x20) };
    give_up()
}

/// Flash writes, each after a look at the supply, as the stock firmware does
/// it: on PC5, with the pin driven high.
struct Writer {
    adc: Adc,
    supply: Pin,
}

impl Writer {
    fn ready(&mut self) {
        watchdog::feed();
        loop {
            match self.adc.sample_pin_with_fluctuation_mv(&self.supply, true) {
                Ok((supply_mv, _)) if supply_mv >= SAFE_SUPPLY_MV => return,
                // Low: wait for it, or for the watchdog.
                Ok(_) => {}
                Err(_) => give_up(),
            }
        }
    }

    fn erase(&mut self, at: u32) {
        self.ready();
        if !flash::erase_and_check(at) {
            give_up()
        }
    }

    fn program(&mut self, at: u32, data: &[u8]) {
        self.ready();
        if !flash::program_and_check(at, data) {
            give_up()
        }
    }
}

/// The way back.
///
/// The bootloader copies `source` to `0x8000` when it finds the marker
/// `source + 1, source, 1`, and does so again after a power cut. So:
///
/// - Before that marker is complete, this image is still at `0x8000` and starts
///   again.
/// - While the stock image is copied, the marker makes the bootloader start over.
/// - When the copy is verified, the first word is programmed to zero. The
///   bootloader then ignores the marker. Erasing it instead would pass through
///   values that nobody chose.
struct Return {
    writer: Writer,
}

impl Return {
    fn void_marker(&mut self) {
        self.writer.program(known::MARKER, &[0; 4]);
    }

    /// The word that makes it valid comes last, on its own.
    fn set_marker(&mut self) {
        let mut order = [0; 8];
        order[..4].copy_from_slice(&known::STOCK_COPY.to_le_bytes());
        order[4] = 1;
        self.void_marker();
        self.writer.erase(known::MARKER);
        self.writer.program(known::MARKER + 4, &order);
        let valid = (known::STOCK_COPY + 1).to_le_bytes();
        self.writer.program(known::MARKER, &valid);
    }

    fn copy(&mut self) {
        let end = known::STOCK_LENGTH.next_multiple_of(flash::SECTOR);
        for offset in (0..end).step_by(flash::SECTOR as usize) {
            self.writer.erase(known::APP + offset);
        }
        let mut page = [0; flash::PAGE as usize];
        for offset in (0..known::STOCK_LENGTH).step_by(flash::PAGE as usize) {
            let length = (known::STOCK_LENGTH - offset).min(flash::PAGE) as usize;
            if !flash::read(known::STOCK_COPY + offset, &mut page[..length]) {
                give_up()
            }
            self.writer.program(known::APP + offset, &page[..length]);
        }
    }

    fn run(mut self) -> ! {
        self.set_marker();
        self.copy();
        if !known::is_stock(known::APP) {
            give_up()
        }
        self.void_marker();
        self.writer.ready();
        flash::lock();
        restart()
    }
}

fn blink(led: &Pin) {
    gpio::set_function_gpio(led);
    set_led(led, false);
    gpio::set_output_enable(led, true);
    for half in 0..2 * BLINKS {
        set_led(led, half % 2 == 0);
        watchdog::feed();
        timer::sleep_ticks(timer::ms(500));
    }
    set_led(led, false);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _rust_entry() -> ! {
    // The bootloader's watchdog is running. It covers the start.
    if clocks::init().is_err() {
        give_up()
    }
    timer::init();
    if watchdog::set_interval_ms(WATCHDOG_MS, CLOCK_MHZ).is_err() {
        give_up()
    }
    watchdog::feed();
    watchdog::start();

    // Read-only from here to the first comment that says otherwise.
    if !known::is_expected_flash() || !known::is_stock(known::STOCK_COPY) {
        give_up()
    }
    let Some(BoardResources {
        led,
        adc,
        flash_voltage_pin,
        ..
    }) = BoardResources::take()
    else {
        give_up()
    };
    let Ok(adc) = Adc::new(adc, known::GEOMETRY) else {
        give_up()
    };

    // Pins, and later the flash.
    if known::is_expected_plug() {
        blink(&led);
    }
    let mut writer = Writer {
        adc,
        supply: flash_voltage_pin,
    };
    writer.ready();
    if !flash::unlock() {
        give_up()
    }
    Return { writer }.run()
}

/// No interrupt is ever enabled.
#[unsafe(no_mangle)]
pub extern "C" fn irq_handler() {}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    give_up()
}
