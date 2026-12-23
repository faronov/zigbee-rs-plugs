//! Fixed BRD4181A GPIO, control-interrupt, clock, and reset adapters.
//!
//! SysTick runs the same [`ControlService`] as the TLSR8258 plugs every 10 ms.
//! The meter is synthetic: it reports a fixed zero load once a second.

use core::{
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, Ordering},
};

use efr32mg21_brd4181a_plug::{RelayOutput, StatusLed, UserButton};
use plug_efr32_proof::storage::ApplicationFlash;
use plug_router_app::{LocalControl, PlugClock};
use router_app::Supervisor;
use zigbee_plug_controller::ControlService;
use zigbee_plug_core::Fault;

const SERVICE_PERIOD_MS: u32 = 10;
/// Pause between two attempts to write a flash that refuses; its length does
/// not matter.
const RETRY_CYCLES: u32 = 100_000;

struct Control {
    relay: RelayOutput,
    led: StatusLed,
    button: UserButton,
    service: ControlService<ApplicationFlash>,
    last_service_ms: u32,
    last_reading_ms: u32,
}

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static mut CONTROL: MaybeUninit<Control> = MaybeUninit::uninit();

/// Consume the fixed GPIO resources and start the control interrupt. The relay
/// is open and closes only on meter readings.
pub fn init_local_control(
    mut relay: RelayOutput,
    mut led: StatusLed,
    button: UserButton,
    service: ControlService<ApplicationFlash>,
    now_ms: u32,
) {
    relay.set_energized(false);
    led.set(false);
    let control = Control {
        relay,
        led,
        button,
        service,
        last_service_ms: now_ms,
        last_reading_ms: now_ms,
    };
    // SAFETY: startup calls this once, and SysTick ignores the state until
    // `INITIALIZED` is published.
    unsafe { core::ptr::addr_of_mut!(CONTROL).write(MaybeUninit::new(control)) };
    INITIALIZED.store(true, Ordering::Release);
}

/// Called by the 1 kHz SysTick handler; the service runs every 10 ms.
pub fn systick_1ms(now_ms: u32) {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: the main loop only uses the state with interrupts masked.
    let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
    if now_ms.wrapping_sub(control.last_service_ms) < SERVICE_PERIOD_MS {
        return;
    }
    control.last_service_ms = now_ms;
    if now_ms.wrapping_sub(control.last_reading_ms) >= plug_efr32_proof::meter::READING_INTERVAL_MS
    {
        control.last_reading_ms = now_ms;
        control
            .service
            .guard_mut()
            .on_reading(now_ms, plug_efr32_proof::meter::READING);
    }
    let outputs = control.service.tick(now_ms, control.button.is_pressed());
    control.relay.set_energized(outputs.relay_on);
    control.led.set(outputs.led_on);
    control.service.secure(now_ms);
    // This proof runs no watchdog, so `feed_watchdog` and `clean` are unused.
}

#[derive(Debug, Default, Clone, Copy)]
pub struct EfrLocalControl;

impl LocalControl for EfrLocalControl {
    type Flash = ApplicationFlash;

    fn with_control<R>(
        &mut self,
        f: impl FnOnce(&mut ControlService<ApplicationFlash>, u32) -> R,
    ) -> R {
        if !INITIALIZED.load(Ordering::Acquire) {
            reset()
        }
        let now_ms = embassy_time::Instant::now().as_millis() as u32;
        cortex_m::interrupt::free(|_| {
            // SAFETY: SysTick is the only other user, and it is masked.
            let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
            let result = f(&mut control.service, now_ms);
            if !control.service.guard().relay_on() {
                control.relay.set_energized(false);
            }
            control.service.secure(now_ms);
            result
        })
    }
}

/// Terminal fault: relay off, fault LED on, and no restart closes the relay.
pub fn enter_fault() -> ! {
    cortex_m::interrupt::free(|_| {
        if INITIALIZED.load(Ordering::Acquire) {
            // SAFETY: interrupts are masked, and nothing runs after this.
            let control = unsafe { &mut *core::ptr::addr_of_mut!(CONTROL).cast::<Control>() };
            control.relay.set_energized(false);
            control.led.set(true);
            // No watchdog and no retained mark here, so this stores itself that
            // no restart may close the relay.
            control.service.guard_mut().latch(Fault::Storage);
            while control.service.stored().fault.is_none() {
                control.service.secure(0);
                cortex_m::asm::delay(RETRY_CYCLES);
            }
        }
        loop {
            cortex_m::asm::wfi();
        }
    })
}

/// Reset is the only safe terminal action before local GPIO ownership exists.
pub fn reset() -> ! {
    cortex_m::peripheral::SCB::sys_reset()
}

#[derive(Debug, Default, Clone, Copy)]
pub struct EfrPlugClock;

impl PlugClock for EfrPlugClock {
    fn now_ms(&mut self) -> u32 {
        embassy_time::Instant::now().as_millis() as u32
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct EfrSupervisor;

impl Supervisor for EfrSupervisor {
    fn heartbeat(&mut self) {
        // No watchdog is claimed by this proof.
    }

    fn max_wait_ms(&self) -> Option<u32> {
        None
    }

    fn reset(&mut self) -> ! {
        reset()
    }
}
