//! TLSR8258 composition shared by all six plug products.
//!
//! The selected product names its board, flash layout and protection limits;
//! the selected meter module builds the fitted meter. The network,
//! relay/protection, metering, reset, and checkpoint lifecycle is owned by
//! [`plug_router_app::PlugRouterApp`].
//!
//! Every object that lives until reset is moved into linker-accounted `.bss`
//! once, as in the zigbee-rs TB-04 router. On the SVC stack they would be
//! permanent occupants that neither the linker nor the stack gate can see.

use core::future::Future;
use core::mem::{MaybeUninit, size_of};
use core::pin::Pin;

use plug_router_app::{PlugRouterApp, PlugStatus};
use router_app::{
    NoDiagnostics, NoSupervisor, ParentRouterApp, PersistentChildren, RouterParts, RouterPolicy,
};
use tlsr8258_hal::gpio;
use tlsr8258_hal::root::RootSlot;
use zigbee_mac::telink::TelinkRouterMac;
use zigbee_plug_controller::PlugController;
use zigbee_plug_core::PlugSettings;
use zigbee_plug_profile::ZigbeePlug;
use zigbee_plug_storage::flash::{self as storage, ApplicationNv, ChildStore, SecurityStore};
use zigbee_plug_storage::{
    AppNvPartition, ChildTablePartition, Partitions, SecurityPartition, split_onboard_flash,
    stack_guard,
};
use zigbee_runtime::ZigbeeDevice;
use zigbee_runtime::node::ZigbeeNode;
use zigbee_runtime::power::PowerMode;
use zigbee_runtime::profile::{ApplicationProfile, DeviceProfile, SmartPlugReporting};
use zigbee_runtime::role::Router;
use zigbee_zcl::clusters::basic::PowerSource;

use crate::local_control;
use crate::meter_task::{self, FittedMeter};
use crate::plug_platform::{TlsrClock, TlsrLocalControl};
use crate::product::{self, board};
use crate::router_support;

const ENDPOINT: u8 = 1;
const BUTTON_DEBOUNCE_MS: u32 = 30;
static ROUTER_POLICY: RouterPolicy = RouterPolicy::DEFAULT;

type Device = ZigbeeDevice<TelinkRouterMac, Router>;
type PlugProfile = DeviceProfile<ZigbeePlug>;
type PlugNode = ZigbeeNode<'static, TelinkRouterMac, SecurityStore, PlugProfile, Router>;
type PlugApp = PlugRouterApp<
    'static,
    TelinkRouterMac,
    SecurityStore,
    ChildStore,
    TlsrLocalControl,
    NoSupervisor,
    NoDiagnostics,
    FittedMeter,
    ApplicationNv,
    TlsrClock,
>;

static SECURITY_SLOT: RootSlot<{ size_of::<SecurityStore>() }> = RootSlot::new();
static PROFILE_SLOT: RootSlot<{ size_of::<PlugProfile>() }> = RootSlot::new();
static APP_SLOT: RootSlot<{ size_of::<PlugApp>() }> = RootSlot::new();
/// The root future's type is unnameable, so its size is fixed here and
/// [`place`] proves at compile time that it fits without waste.
static FUTURE_SLOT: RootSlot<FUTURE_SLOT_BYTES> = RootSlot::new();
const FUTURE_SLOT_BYTES: usize = 4_296;
const ROOT_SLOT_SLACK: usize = 64;

fn place<T: 'static, const N: usize>(slot: &'static RootSlot<N>, value: T) -> &'static mut T {
    const { assert!(N - size_of::<T>() < ROOT_SLOT_SLACK, "root slot oversized") };
    match slot.claim(value) {
        Ok(value) => value,
        // `init` runs once per reset; a second claim is a firmware bug.
        Err(_) => local_control::enter_fault(),
    }
}

/// Relay and LED before [`local_control`] owns them.
struct StartupOutputs {
    relay: gpio::Pin,
    led: gpio::Pin,
}

impl StartupOutputs {
    /// Startup failure: relay off, fault LED on, no further progress.
    fn fail(&self) -> ! {
        board::set_relay(&self.relay, false);
        board::set_led(&self.led, true);
        loop {
            core::hint::spin_loop();
        }
    }
}

#[inline(never)]
fn build_profile(outputs: &StartupOutputs) -> &'static mut PlugProfile {
    match ZigbeePlug::new(SmartPlugReporting::default()) {
        Ok(plug) => place(&PROFILE_SLOT, plug.into_device_profile(ENDPOINT)),
        Err(_) => outputs.fail(),
    }
}

#[inline(never)]
fn open_security_store(partition: SecurityPartition) -> &'static mut SecurityStore {
    place(
        &SECURITY_SLOT,
        storage::security_store(partition, product::PRODUCT.flash),
    )
}

/// Build the MAC and the router device straight into static storage.
///
/// Kept out of [`init`] so the by-value MAC moves are temporaries of this
/// short-lived frame instead of the entry frame.
#[inline(never)]
fn build_device(
    ieee_address: zigbee_types::IeeeAddress,
    aes: tlsr8258_hal::peripherals::Aes,
    outputs: &StartupOutputs,
    profile: &PlugProfile,
) -> &'static mut Device {
    let Ok(mut mac) = TelinkRouterMac::with_extended_address(ieee_address) else {
        outputs.fail()
    };
    if mac.install_aes_engine(aes).is_err() {
        outputs.fail()
    }

    static mut DEVICE_STORAGE: MaybeUninit<Device> = MaybeUninit::uninit();
    ZigbeeDevice::builder(mac)
        .power_mode(PowerMode::AlwaysOn)
        .manufacturer(product::PRODUCT.stock_manufacturer.unwrap_or("zigbee-rs"))
        .model(product::PRODUCT.stock_model)
        .power_source(PowerSource::MainsSinglePhase)
        .endpoint(
            profile.endpoint(),
            profile.profile_id(),
            profile.device_id(),
            |endpoint| profile.configure_endpoint(endpoint),
        )
        // SAFETY: only `init` calls this, after `build_profile`, which
        // halts on a second claim; so this is the only reference ever taken.
        .build_router_into(unsafe { &mut *core::ptr::addr_of_mut!(DEVICE_STORAGE) })
}

/// Build the plug application into its slot. Out of line like
/// [`build_device`], so its by-value moves never coexist with that frame.
#[inline(never)]
fn build_app(
    node: PlugNode,
    children: ChildTablePartition,
    app_nv: AppNvPartition,
    meter: FittedMeter,
    outputs: &StartupOutputs,
) -> &'static mut PlugApp {
    let layout = product::PRODUCT.flash;
    let Ok(router) = ParentRouterApp::new(
        node,
        PersistentChildren::new(storage::child_table_store(children, layout)),
        &ROUTER_POLICY,
        RouterParts::new(
            PlugStatus::new(TlsrLocalControl),
            NoSupervisor,
            NoDiagnostics,
        ),
    ) else {
        outputs.fail()
    };
    let Ok(app_nv) = storage::application_nv(app_nv, layout) else {
        outputs.fail()
    };
    let controller = PlugController::new(
        PlugSettings::default(),
        product::PROTECTION_CONFIG,
        BUTTON_DEBOUNCE_MS,
    );
    match PlugRouterApp::new(router, controller, meter, app_nv, TlsrClock::new()) {
        Ok(app) => place(&APP_SLOT, app),
        Err(_) => outputs.fail(),
    }
}

pub fn run() -> ! {
    stack_guard::arm();
    let future = init();
    // The root future lives in `FUTURE_SLOT` and never moves once pinned. It
    // completes only on a fatal error.
    let _ = tlsr8258_rt::block_on_pinned(future);
    local_control::enter_fault()
}

#[inline(never)]
fn init() -> Pin<&'static mut impl Future> {
    let Some(resources) = board::BoardResources::take() else {
        loop {
            core::hint::spin_loop();
        }
    };
    // First action after reset: actively hold the relay off. The reset vector
    // has already enabled the GPIO clock; this needs no other clock setup.
    resources.hold_relay_off();

    let clocks_ready = tlsr8258_hal::clocks::init().is_ok();
    // Timer0 backs every bounded HAL wait and the ADC-based Zbit flash
    // voltage guard.
    tlsr8258_hal::timer::init();
    let gpio_ready = resources.initialize_safe().is_ok();

    let board::BoardResources {
        relay,
        led,
        button,
        metering,
        flash,
        aes,
        #[cfg(feature = "meter-bl0942")]
        uart,
        adc,
        flash_voltage_pin,
        ..
    } = resources;
    let outputs = StartupOutputs { relay, led };
    // Unknown clocks would mistime every UART, radio and relay operation.
    if !clocks_ready || !gpio_ready {
        outputs.fail()
    }

    let layout = product::PRODUCT.flash;
    let Some(ieee_address) = router_support::factory_ieee(layout.capacity) else {
        outputs.fail()
    };
    if !router_support::install_flash_voltage_guard(adc, flash_voltage_pin, layout.capacity) {
        outputs.fail()
    }

    let profile = build_profile(&outputs);
    // Hardware AES is installed before any key material is touched below.
    let device = build_device(ieee_address, aes, &outputs, profile);

    let Partitions {
        children,
        app_nv,
        security,
        ..
    } = split_onboard_flash(flash);
    let security = open_security_store(security);
    if device
        .reset_security_state_if_identity_changed(security, ieee_address)
        .is_err()
    {
        outputs.fail()
    }

    #[cfg(feature = "meter-bl0942")]
    let meter = meter_task::fitted_meter(metering, uart);
    #[cfg(feature = "meter-bl0937")]
    let meter = meter_task::fitted_meter(metering);
    let Some(meter) = meter else { outputs.fail() };
    let app = build_app(
        ZigbeeNode::new(device, security, profile),
        children,
        app_nv,
        meter,
        &outputs,
    );

    let startup = app.startup_outputs();
    let StartupOutputs { relay, led } = outputs;
    local_control::init(
        relay,
        led,
        button,
        board::set_relay,
        board::set_led,
        board::button_pressed,
        startup.relay_on,
    );

    let future = place(&FUTURE_SLOT, drive(app));
    // SAFETY: `future` is the only reference into `FUTURE_SLOT`, which is
    // `'static` and never reused, so the value can never move again.
    unsafe { Pin::new_unchecked(future) }
}

/// Run the plug until its first fatal error.
async fn drive(app: &'static mut PlugApp) {
    if app.initialize().await.is_err() {
        return;
    }
    while app.step().await.is_ok() {
        stack_guard::check();
    }
}
