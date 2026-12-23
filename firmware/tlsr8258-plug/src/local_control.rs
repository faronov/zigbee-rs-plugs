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
//! usual. A tick without a complete meter frame does no division and no
//! allocation.

use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

use bl0942::{Calibration, Link, LinkEvent, Port, PortError, RawFrame};
use plug_router_app::LocalControl;
use tlsr8258_hal::gpio::Pin;
use tlsr8258_hal::uart::Uart;
use tlsr8258_hal::{mmio, pm, timer, watchdog};
use zigbee_plug_controller::{ControlService, Outputs};
use zigbee_plug_core::{Reading, RetainedMark, StartupCause, TickMillis};

use crate::product::{self, board};

const TIMER_PERIOD_MS: u32 = 10;
/// Hardware watchdog period. The interrupt feeds it every 10 ms; the longest
/// legitimate gap is one flash sector erase with interrupts masked, well below
/// a second.
const WATCHDOG_PERIOD_MS: u32 = 4_000;
const WATCHDOG_CLOCK_MHZ: u32 = timer::TICKS_PER_MS / 1_000;
const _: () = assert!(watchdog::capture_value(WATCHDOG_PERIOD_MS, WATCHDOG_CLOCK_MHZ).is_ok());

/// Scratch registers that only a power cycle clears. A watchdog reset keeps
/// them, so they carry the guard state across it (see [`RetainedMark`]).
const MARK_REGISTERS: [u8; 2] = [pm::DEEP_ANA_REG0, pm::DEEP_ANA_REG1];

const METER_ADDRESS: u8 = 0;
pub const CALIBRATION: Calibration = Calibration::common_reference_board();

/// The metering UART behind [`Link`].
struct MeterPort {
    uart: Uart,
    /// Resets since the last clean read.
    resets: u8,
}

/// Every so many lost frames the UART is set up again from scratch. That takes
/// milliseconds, so a single lost frame only drains and clears it.
const FULL_RESET_INTERVAL: u8 = 4;
const UART_FIFO_BYTES: usize = 8;

impl Port for MeterPort {
    fn read(&mut self) -> Result<Option<u8>, PortError> {
        let byte = self.uart.try_read().map_err(|_| PortError)?;
        if byte.is_some() {
            self.resets = 0;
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
        self.resets = self.resets.wrapping_add(1);
        if self.resets.is_multiple_of(FULL_RESET_INTERVAL) {
            // Cannot fail: the configuration was accepted once.
            let _ = self.uart.reset();
        }
    }
}

struct Control {
    relay: Pin,
    led: Pin,
    button: Pin,
    service: ControlService,
    clock: TickMillis,
    link: Link,
    port: MeterPort,
    /// Newest plausible frame the main loop has not taken yet.
    frame: Option<RawFrame>,
    applied_relay_on: bool,
    applied_led_on: bool,
    /// Last mark written, once the main loop allows it.
    mark: Option<RetainedMark>,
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
                    },
                );
            }
            LinkEvent::Implausible(_) => self.service.guard_mut().on_implausible(),
            // Silence has its own deadline in the guard.
            LinkEvent::Idle | LinkEvent::Lost => {}
        }

        let Outputs {
            relay_on,
            led_on,
            feed_watchdog,
        } = self
            .service
            .tick(now_ms, board::button_pressed(&self.button));
        self.apply_relay(relay_on);
        if led_on != self.applied_led_on {
            board::set_led(&self.led, led_on);
            self.applied_led_on = led_on;
        }
        self.update_mark();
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

    fn update_mark(&mut self) {
        let mark = RetainedMark::of(self.service.guard());
        if self.mark.is_some_and(|written| written != mark) {
            write_mark(mark);
            self.mark = Some(mark);
        }
    }
}

fn write_mark(mark: RetainedMark) {
    for (register, value) in MARK_REGISTERS.into_iter().zip(mark.bytes()) {
        // A register that cannot be written fails its complement check at the
        // next watchdog reset, which keeps the relay off.
        let _ = mmio::analog_write(register, value);
    }
}

/// Why the chip started. Call it before [`init`].
pub fn startup_cause() -> StartupCause {
    let mut bytes = [0u8; 2];
    for (byte, register) in bytes.iter_mut().zip(MARK_REGISTERS) {
        // An unreadable register must not look like a power cycle.
        *byte = mmio::analog_read(register).unwrap_or(0xFF);
    }
    RetainedMark::startup_cause(bytes)
}

/// Take over the pins and the metering UART and start the interrupt.
///
/// The radio driver must exist already: its constructor masks all interrupts.
/// The relay is open and stays open until the application restores its state.
pub fn init(relay: Pin, led: Pin, button: Pin, uart: Uart) {
    timer::start_timer1();
    let Some(clock) = TickMillis::new(timer::TICKS_PER_MS, timer::now_ticks1()) else {
        enter_fault()
    };
    let Ok(link) = Link::new(METER_ADDRESS, CALIBRATION, 0) else {
        enter_fault()
    };
    board::set_relay(&relay, false);
    board::set_led(&led, false);
    let control = Control {
        relay,
        led,
        button,
        service: ControlService::new(product::PROTECTION_CONFIG, 0),
        clock,
        link,
        port: MeterPort { uart, resets: 0 },
        frame: None,
        applied_relay_on: false,
        applied_led_on: false,
        mark: None,
    };
    // SAFETY: `init` runs once, and the interrupt ignores the state until
    // `INITIALIZED` is published.
    unsafe { core::ptr::addr_of_mut!(CONTROL).write(MaybeUninit::new(control)) };

    timer::clear_timer1_irq_pending();
    timer::set_timer1_capture_ticks(timer::now_ticks1().wrapping_add(timer::ms(TIMER_PERIOD_MS)));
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

/// The start is stored: from now on the scratch registers describe this life.
///
/// Until then they keep what the last life left, so a reset during startup
/// loses nothing.
pub fn start_marking() {
    with_state(|control, _| {
        let mark = RetainedMark::of(control.service.guard());
        write_mark(mark);
        control.mark = Some(mark);
    });
}

/// Service Timer1 from the shared interrupt vector.
///
/// Out of line so it stays in flash: inlined into the vector it would occupy
/// RAM code. Interrupts are masked during flash erase and program, so
/// execution in place is always safe.
#[inline(never)]
pub fn handle_timer_irq() {
    if !timer::timer1_irq_pending() {
        return;
    }
    timer::clear_timer1_irq_pending();
    let now_ticks = timer::now_ticks1();
    timer::set_timer1_capture_ticks(now_ticks.wrapping_add(timer::ms(TIMER_PERIOD_MS)));
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: the main loop only uses the state with interrupts masked.
    let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
    let now_ms = control.clock.update(now_ticks);
    control.interrupt(now_ms);
}

fn with_state<R>(f: impl FnOnce(&mut Control, u32) -> R) -> R {
    if !INITIALIZED.load(Ordering::Acquire) {
        enter_fault()
    }
    mmio::with_irqs_disabled(|| {
        // SAFETY: the interrupt is the only other user, and it is masked.
        let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
        let now_ms = control.clock.update(timer::now_ticks1());
        f(control, now_ms)
    })
}

/// The newest meter frame since the last call.
pub fn take_frame() -> Option<RawFrame> {
    with_state(|control, _| control.frame.take())
}

pub struct TlsrLocalControl;

impl LocalControl for TlsrLocalControl {
    fn with_control<R>(&mut self, f: impl FnOnce(&mut ControlService, u32) -> R) -> R {
        with_state(|control, now_ms| {
            let result = f(&mut control.service, now_ms);
            // Opening never waits for the next interrupt.
            if !control.service.guard().relay_on() {
                control.apply_relay(false);
            }
            result
        })
    }
}

/// Terminal fault: relay off, fault LED on, until the next power cycle.
///
/// The watchdog is stopped on purpose: the cause is still there after a
/// restart, and the plug would only switch the load on and off.
pub fn enter_fault() -> ! {
    watchdog::stop();
    mmio::with_irqs_disabled(|| {
        if INITIALIZED.load(Ordering::Acquire) {
            // SAFETY: interrupts are masked, and nothing runs after this.
            let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
            board::set_relay(&control.relay, false);
            board::set_led(&control.led, true);
        }
        loop {
            core::hint::spin_loop();
        }
    })
}
