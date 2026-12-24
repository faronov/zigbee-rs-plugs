//! The first image sent to a stock Tuya plug over the air (`T0`).
//!
//! It answers one question: does an image of ours start behind the stock
//! bootloader, and does the stock firmware come back without opening the plug?
//! It has no radio, relay or meter code. It
//!
//! 1. checks that the stock image it brought along is intact;
//! 2. blinks the LED for [`BLINKS`] seconds, if the board is the known one;
//! 3. copies the stock image back, verifies it, and restarts.
//!
//! When this runs, the stock firmware is already gone from its place, but its
//! copy, the calibration and the address are not. So nothing is written unless
//! the flash, the bootloader and the copy are the known ones and the supply is
//! good, measured before every single write. Otherwise this image waits, in the
//! RAM and without a restart: before the order to the bootloader a restart
//! gains nothing, and after it the bootloader would copy, and that one looks
//! neither at the supply nor at the result. The power may fail at any moment:
//! see [`Return`].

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
/// The limit of the chip maker's SDK for flash that needs a steady supply.
const STEADY_SUPPLY_MV: u16 = 500;
/// Good samples in a row, 1 ms apart, after one that was not.
const SETTLED: u32 = 50;
const ATTEMPTS: u32 = 5;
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

fn pause(ms: u32) {
    for _ in 0..ms {
        watchdog::feed();
        timer::sleep_ticks(timer::ms(1));
    }
}

/// Do nothing until the power goes. Everything is still there.
fn hold() -> ! {
    loop {
        pause(1);
    }
}

/// Flash writes, each after a look at the supply, as the stock firmware does
/// it: on PC5, with the pin driven high.
struct Writer {
    adc: Adc,
    supply: Pin,
}

impl Writer {
    /// A reading that fails is no good supply.
    fn is_supplied(&mut self) -> bool {
        self.adc
            .sample_pin_with_fluctuation_mv(&self.supply, true)
            .is_ok_and(|(supply_mv, fluctuation_mv)| {
                supply_mv >= SAFE_SUPPLY_MV && fluctuation_mv < STEADY_SUPPLY_MV
            })
    }

    /// Returns only when the supply is good, however long that takes.
    fn ready(&mut self) {
        watchdog::feed();
        if self.is_supplied() {
            return;
        }
        let mut good = 0;
        while good < SETTLED {
            pause(1);
            good = if self.is_supplied() { good + 1 } else { 0 };
        }
    }

    #[must_use]
    fn unlock(&mut self) -> bool {
        flash::is_unlocked() || {
            self.ready();
            flash::unlock_and_check()
        }
    }

    #[must_use]
    fn lock(&mut self) -> bool {
        self.ready();
        flash::lock_and_check()
    }

    #[must_use]
    fn erase(&mut self, at: u32) -> bool {
        self.ready();
        flash::erase_and_check(at)
    }

    #[must_use]
    fn program(&mut self, at: u32, data: &[u8]) -> bool {
        self.ready();
        flash::program_and_check(at, data)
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
    #[must_use]
    fn void_marker(&mut self) -> bool {
        self.writer.program(known::MARKER, &[0; 4])
    }

    /// The marker is valid when its first word is the sum of the other two. An
    /// interrupted write can leave any mix of old and new bits, so each word is
    /// written and compared on its own, and the sum comes last. Then no such
    /// mix is valid with a state that the bootloader acts on.
    #[must_use]
    fn set_marker(&mut self) -> bool {
        self.void_marker()
            && self.writer.erase(known::MARKER)
            && self
                .writer
                .program(known::MARKER + 4, &known::STOCK_COPY.to_le_bytes())
            && self.writer.program(known::MARKER + 8, &1u32.to_le_bytes())
            && self
                .writer
                .program(known::MARKER, &(known::STOCK_COPY + 1).to_le_bytes())
    }

    #[must_use]
    fn copy(&mut self) -> bool {
        let end = known::STOCK_LENGTH.next_multiple_of(flash::SECTOR);
        for offset in (0..end).step_by(flash::SECTOR as usize) {
            if !self.writer.erase(known::APP + offset) {
                return false;
            }
        }
        let mut page = [0; flash::PAGE as usize];
        for offset in (0..known::STOCK_LENGTH).step_by(flash::PAGE as usize) {
            let length = (known::STOCK_LENGTH - offset).min(flash::PAGE) as usize;
            if !flash::read(known::STOCK_COPY + offset, &mut page[..length])
                || !self.writer.program(known::APP + offset, &page[..length])
            {
                return false;
            }
        }
        known::is_stock(known::APP)
    }

    fn run(mut self) -> ! {
        // Until the order is complete, the loader stays in its place.
        if !(0..ATTEMPTS).any(|_| self.writer.unlock()) || !(0..ATTEMPTS).any(|_| self.set_marker())
        {
            hold()
        }
        if (0..ATTEMPTS).any(|_| self.copy()) && (0..ATTEMPTS).any(|_| self.void_marker()) {
            // If this fails, the stock firmware does it after its next write.
            let _ = (0..ATTEMPTS).any(|_| self.writer.lock());
        }
        // Without a good copy the bootloader makes one more. It is the last
        // chance, and it needs a good supply too.
        self.writer.ready();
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

    // Only reads. Again and again, in case it is the reading that fails.
    while !known::is_expected_flash() || !known::is_stock(known::STOCK_COPY) {
        pause(1_000);
    }
    let Some(BoardResources {
        led,
        adc,
        flash_voltage_pin,
        ..
    }) = BoardResources::take()
    else {
        hold()
    };
    let Ok(adc) = Adc::new(adc, known::GEOMETRY) else {
        hold()
    };
    if known::is_expected_board() {
        blink(&led);
    }
    let writer = Writer {
        adc,
        supply: flash_voltage_pin,
    };
    Return { writer }.run()
}

/// No interrupt is ever enabled.
#[unsafe(no_mangle)]
pub extern "C" fn irq_handler() {}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    give_up()
}
