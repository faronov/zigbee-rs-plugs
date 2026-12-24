//! The 10 ms control interrupt: meter link, protection, button, relay, LED and
//! watchdog.
//!
//! Telink's MAC and BDB use bounded synchronous waits inside async methods, so
//! the main loop stands still during a scan or a join. Everything that keeps
//! the load safe therefore runs here, in
//! [`zigbee_plug_controller::ControlService`]; the main loop uses the same
//! object with interrupts masked.
//!
//! The handler must stay short. While it runs, a received frame waits for its
//! acknowledgement, and the peer accepts that only some 30 us later than
//! usual. It divides only in the voltage check that some flash parts need before
//! a write. It programs the flash only to make a trip, an
//! overload or a changed relay durable; that can cost an acknowledgement.

use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

use bl0942::{Calibration, Link, LinkEvent, Port, PortError, RawFrame};
use plug_router_app::LocalControl;
use tlsr8258_hal::gpio::Pin;
use tlsr8258_hal::uart::Uart;
use tlsr8258_hal::{mmio, pm, timer, watchdog};
use zigbee_plug_controller::{ControlClock, ControlService, ControlTimers, Outputs};
use zigbee_plug_core::{Fault, Reading, RetainedMark, StartupCause};
use zigbee_plug_storage::flash::PlugStateFlash;

use crate::product::{self, board};

const TIMER_PERIOD_MS: u32 = 10;
/// Hardware watchdog period. The interrupt feeds it every 10 ms; the longest
/// legitimate gap is one flash sector erase with interrupts masked, well below
/// a second.
const WATCHDOG_PERIOD_MS: u32 = 4_000;
const WATCHDOG_CLOCK_MHZ: u32 = timer::TICKS_PER_MS / 1_000;
const _: () = assert!(watchdog::capture_value(WATCHDOG_PERIOD_MS, WATCHDOG_CLOCK_MHZ).is_ok());

/// Scratch registers that only a power cycle clears. A watchdog reset keeps
/// them, so they tell the next start how this one ended ([`RetainedMark`]).
const MARK_REGISTERS: [u8; 2] = [pm::DEEP_ANA_REG0, pm::DEEP_ANA_REG1];
/// `Wd_status`: bit 0 is set by a watchdog reset, cleared by a power cycle or
/// by writing 1 (TLSR8258 datasheet, timer section).
const WATCHDOG_STATUS: u32 = mmio::REG_BASE + 0x72;
const WATCHDOG_RESET: u8 = 1 << 0;

const METER_ADDRESS: u8 = 0;
pub const CALIBRATION: Calibration = Calibration::common_reference_board();

/// The metering UART behind [`Link`].
struct MeterPort {
    uart: Uart,
    /// Answers lost in a row.
    lost: u8,
}

/// After so many lost answers in a row the UART is set up again from scratch.
/// That takes milliseconds and divides, so the main loop does it.
const LOST_BEFORE_SETUP: u8 = 4;
const UART_FIFO_BYTES: usize = 8;

impl Port for MeterPort {
    fn read(&mut self) -> Result<Option<u8>, PortError> {
        let byte = self.uart.try_read().map_err(|_| PortError)?;
        if byte.is_some() {
            self.lost = 0;
        }
        Ok(byte)
    }

    fn write_request(&mut self, bytes: [u8; 2]) -> Result<(), PortError> {
        // The FIFO is empty: the last request left it a second ago.
        for byte in bytes {
            if !self.uart.try_write(byte).map_err(|_| PortError)? {
                return Err(PortError);
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        for _ in 0..UART_FIFO_BYTES {
            if matches!(self.uart.try_read(), Ok(None)) {
                break;
            }
        }
        self.lost = self.lost.saturating_add(1);
    }
}

/// Timer0 is the clock, Timer1 makes the period.
struct Timers;

impl ControlTimers for Timers {
    const TICKS_PER_MS: u32 = timer::TICKS_PER_MS;

    fn clock_ticks(&self) -> u32 {
        timer::now_ticks()
    }

    fn start_period_timer(&mut self) {
        timer::start_timer1();
    }

    fn set_period_capture(&mut self, ticks: u32) {
        timer::set_timer1_capture_ticks(ticks);
    }

    fn take_period(&mut self) -> bool {
        let reached = timer::timer1_irq_pending();
        if reached {
            timer::clear_timer1_irq_pending();
        }
        reached
    }
}

struct Control {
    relay: Pin,
    led: Pin,
    button: Pin,
    service: ControlService<PlugStateFlash>,
    clock: ControlClock<Timers>,
    link: Link,
    port: MeterPort,
    /// Newest plausible frame the main loop has not taken yet.
    frame: Option<RawFrame>,
    applied_relay_on: bool,
    applied_led_on: bool,
    /// The mark in the scratch registers, read back after it was written.
    mark: [u8; 2],
}

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static mut CONTROL: MaybeUninit<Control> = MaybeUninit::uninit();

impl Control {
    fn interrupt(&mut self, now_ms: u32) {
        match self.link.poll(now_ms, &mut self.port) {
            LinkEvent::Reading(reading) => {
                self.frame = Some(reading.frame);
                self.service.guard_mut().on_reading(
                    now_ms,
                    Reading {
                        voltage_mv: reading.measurement.voltage_mv,
                        current_ma: reading.measurement.current_ma,
                        active_power_mw: reading.measurement.active_power_mw,
                        suspect: reading.suspect,
                    },
                );
            }
            LinkEvent::Implausible(_) => self.service.guard_mut().on_implausible(false),
            LinkEvent::Broken(_) => self.service.guard_mut().on_implausible(true),
            LinkEvent::Lost => self.service.guard_mut().on_lost(),
            LinkEvent::Idle => {}
        }
        self.service.note_meter(self.link.is_waiting());

        let Outputs {
            relay_on,
            led_on,
            feed_watchdog,
            clean,
        } = self
            .service
            .tick(now_ms, board::button_pressed(&self.button));
        self.apply_relay(relay_on);
        if led_on != self.applied_led_on {
            board::set_led(&self.led, led_on);
            self.applied_led_on = led_on;
        }
        self.update_mark(clean);
        self.service.secure(now_ms);
        // Last, after everything above was enforced.
        if feed_watchdog {
            watchdog::feed();
        }
    }

    fn apply_relay(&mut self, on: bool) {
        if on != self.applied_relay_on {
            board::set_relay(&self.relay, on);
            self.applied_relay_on = on;
        }
    }

    /// A register that does not take the mark could keep an old "clean" one.
    fn update_mark(&mut self, clean: bool) {
        let mark = RetainedMark::of(clean);
        if mark == self.mark {
            return;
        }
        if write_mark(mark) {
            self.mark = mark;
        } else {
            self.service.guard_mut().latch(Fault::Storage);
            self.apply_relay(false);
        }
    }
}

/// Whether both registers hold `mark` now.
fn write_mark(mark: [u8; 2]) -> bool {
    MARK_REGISTERS
        .into_iter()
        .zip(mark)
        .all(|(register, value)| {
            mmio::analog_write(register, value).is_ok() && mmio::analog_read(register) == Ok(value)
        })
}

/// Why the chip started. The answer is used up: the mark then says that a
/// reset must not close the relay, until the interrupt knows better.
///
/// `None` if the scratch registers cannot be written.
pub fn startup_cause() -> Option<StartupCause> {
    // SAFETY: a documented status register without side effects on reads. The
    // write clears only the flag just read.
    let watchdog = unsafe {
        let flag = mmio::r8(WATCHDOG_STATUS) & WATCHDOG_RESET;
        mmio::w8(WATCHDOG_STATUS, flag);
        flag != 0
    };
    // An unreadable register must not look like a power cycle.
    let mark = MARK_REGISTERS.map(|register| mmio::analog_read(register).unwrap_or(0xFF));
    write_mark(RetainedMark::OTHER).then(|| RetainedMark::startup_cause(watchdog, mark))
}

/// Take over the pins and the metering UART and start the interrupt.
///
/// The radio driver must exist already: its constructor masks all interrupts.
/// The relay is open and closes only on the meter's readings.
///
/// Out of line, so its temporaries are gone before the application is built.
#[inline(never)]
pub fn init(
    relay: Pin,
    led: Pin,
    button: Pin,
    uart: Uart,
    flash: PlugStateFlash,
    cause: StartupCause,
) {
    let Some(mut clock) = ControlClock::new(Timers) else {
        enter_fault()
    };
    let Ok(link) = Link::new(METER_ADDRESS, CALIBRATION, 0) else {
        enter_fault()
    };
    let Ok(service) = ControlService::start(product::PROTECTION_CONFIG, flash, cause, 0) else {
        enter_fault()
    };
    board::set_relay(&relay, false);
    board::set_led(&led, false);
    clock.start(TIMER_PERIOD_MS);
    let control = Control {
        relay,
        led,
        button,
        service,
        clock,
        link,
        port: MeterPort { uart, lost: 0 },
        frame: None,
        applied_relay_on: false,
        applied_led_on: false,
        mark: RetainedMark::OTHER,
    };
    // SAFETY: `init` runs once, and the interrupt ignores the state until
    // `INITIALIZED` is published.
    unsafe { core::ptr::addr_of_mut!(CONTROL).write(MaybeUninit::new(control)) };

    INITIALIZED.store(true, Ordering::Release);
    timer::set_timer1_irq_enable(true);
    // The radio driver enables interrupts only once the node is a running
    // router. A factory-new plug that searches needs them now.
    // SAFETY: Timer1's handler and state are in place, and the radio masks its
    // own sources until it arms them.
    unsafe { mmio::w8(mmio::REG_IRQ_EN, 1) };

    // From here on only the interrupt feeds the watchdog. The interval is
    // checked at compile time.
    let _ = watchdog::set_interval_ms(WATCHDOG_PERIOD_MS, WATCHDOG_CLOCK_MHZ);
    watchdog::feed();
    watchdog::start();
}

/// Service Timer1 from the shared interrupt vector.
///
/// Out of line so it stays in flash: inlined into the vector it would occupy
/// RAM code. Interrupts are masked during flash erase and program, so
/// execution in place is always safe.
#[inline(never)]
pub fn handle_timer_irq() {
    if !Timers.take_period() {
        return;
    }
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: the main loop only uses the state with interrupts masked.
    let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
    let now_ms = control.clock.now_ms();
    control.interrupt(now_ms);
}

fn with_state<R>(f: impl FnOnce(&mut Control, u32) -> R) -> R {
    if !INITIALIZED.load(Ordering::Acquire) {
        enter_fault()
    }
    mmio::with_irqs_disabled(|| {
        // SAFETY: the interrupt is the only other user, and it is masked.
        let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
        let now_ms = control.clock.now_ms();
        f(control, now_ms)
    })
}

/// The newest meter frame since the last call, with the running total of
/// energy steps. Also sets the UART up again if the meter stopped answering.
pub fn take_frame() -> Option<(RawFrame, u32)> {
    with_state(|control, _| {
        if control.port.lost >= LOST_BEFORE_SETUP {
            control.port.lost = 0;
            // Cannot fail: the configuration was accepted once.
            let _ = control.port.uart.reset();
        }
        let frame = control.frame.take()?;
        Some((frame, control.link.energy_counts()))
    })
}

pub struct TlsrLocalControl;

impl LocalControl for TlsrLocalControl {
    type Flash = PlugStateFlash;

    fn with_control<R>(
        &mut self,
        f: impl FnOnce(&mut ControlService<PlugStateFlash>, u32) -> R,
    ) -> R {
        with_state(|control, now_ms| {
            let result = f(&mut control.service, now_ms);
            // Opening never waits for the next interrupt.
            if !control.service.guard().relay_on() {
                control.apply_relay(false);
            }
            control.service.secure(now_ms);
            result
        })
    }
}

/// The application ended with an error: relay off, and a restart as in
/// [`enter_fault`], but only once the flash agrees.
///
/// The interrupt still runs and repeats the withdrawal. A power cut before the
/// restart then finds nothing that closes the relay. If the flash keeps
/// refusing, the interrupt stops feeding the watchdog, as for any main loop
/// that does not come back.
pub fn stop() -> ! {
    TlsrLocalControl.with_control(|control, now_ms| control.shut_down(now_ms));
    while !with_state(|control, _| control.service.is_secured()) {}
    enter_fault()
}

/// Fatal error: relay off, fault LED on, and a restart by the watchdog.
///
/// The mark makes that restart keep the relay open, whatever is stored, and
/// store this before anything else. So this needs no flash write, which would
/// neither fit on every stack that can panic nor be safe after an overflow.
/// Every such restart counts towards `MAX_WATCHDOG_RESETS`.
///
/// Without a running control interrupt, or without a mark, the plug halts.
pub fn enter_fault() -> ! {
    mmio::with_irqs_disabled(|| {
        watchdog::stop();
        if INITIALIZED.load(Ordering::Acquire) {
            // SAFETY: interrupts are masked, and nothing runs after this.
            let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
            board::set_relay(&control.relay, false);
            board::set_led(&control.led, true);
            if write_mark(RetainedMark::OTHER) {
                let _ = watchdog::set_interval_ms(WATCHDOG_PERIOD_MS, WATCHDOG_CLOCK_MHZ);
                watchdog::feed();
                watchdog::start();
            }
        }
        loop {
            core::hint::spin_loop();
        }
    })
}
