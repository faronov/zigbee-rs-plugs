//! TLSR8258 composition shared by the plug products.
//!
//! The selected product names its board, flash layout and protection limits.
//! Relay, metering and protection run in [`crate::local_control`]; the
//! network and reset lifecycle is owned by
//! [`plug_router_app::PlugRouterApp`].
//!
//! Every object that lives until reset is moved into linker-accounted `.bss`
//! once, as in the zigbee-rs TB-04 router. On the SVC stack they would be
//! permanent occupants that neither the linker nor the stack gate can see.

use core::convert::Infallible;
use core::future::Future;
use core::mem::{MaybeUninit, size_of};
use core::pin::Pin;

use plug_router_app::{AllowedMoments, PlugRouterApp, PlugStatus, Prepared};
use router_app::{NoDiagnostics, ParentRouterApp, PersistentChildren, RouterParts, RouterPolicy};
use tlsr8258_hal::flash::{FlashLock, limit_writes, make_writable};
use tlsr8258_hal::gpio;
use tlsr8258_hal::root::RootSlot;
use tlsr8258_hal::timer;
use zigbee_mac::telink::TelinkRouterMac;
use zigbee_plug_controller::FlashStop;
use zigbee_plug_hardware::FlashRegion;
use zigbee_plug_profile::ZigbeePlug;
use zigbee_plug_storage::flash as storage;
use zigbee_plug_storage::{
    ChildTablePartition, GpProxyPartition, Partitions, SecurityPartition, split_onboard_flash,
    stack_guard,
};
use zigbee_runtime::ZigbeeDevice;
use zigbee_runtime::node::ZigbeeNode;
use zigbee_runtime::power::PowerMode;
use zigbee_runtime::profile::{ApplicationProfile, DeviceProfile, SmartPlugReporting};
use zigbee_runtime::role::Router;
use zigbee_zcl::clusters::basic::PowerSource;

use crate::local_control::{self, PlugSupervisor, TlsrLocalControl};
use crate::meter::{self, Bl0942Meter};
use crate::plug_platform::TlsrClock;
use crate::product::{self, board};
use crate::router_support;

const ENDPOINT: u8 = 1;
static ROUTER_POLICY: RouterPolicy = RouterPolicy::DEFAULT;

/// The journals of the network stack wait for the control interrupt.
type Moments = AllowedMoments<TlsrLocalControl>;
type ChildStore = Prepared<storage::ChildStore<Moments>>;
type SecurityStore = Prepared<storage::SecurityStore<Moments>>;
type GpSectors = storage::GpProxySectors<Moments>;
type GpStore = Prepared<storage::GpProxyStore<'static, Moments>>;
type Device = ZigbeeDevice<TelinkRouterMac, Router>;
type PlugProfile = DeviceProfile<ZigbeePlug>;
type PlugNode = ZigbeeNode<'static, TelinkRouterMac, SecurityStore, PlugProfile, Router>;
type PlugApp = PlugRouterApp<
    'static,
    TelinkRouterMac,
    SecurityStore,
    ChildStore,
    TlsrLocalControl,
    PlugSupervisor,
    NoDiagnostics,
    Bl0942Meter,
    TlsrClock,
>;

static SECURITY_SLOT: RootSlot<{ size_of::<SecurityStore>() }> = RootSlot::new();
static GP_SECTORS_SLOT: RootSlot<{ size_of::<GpSectors>() }> = RootSlot::new();
static GP_STORE_SLOT: RootSlot<{ size_of::<GpStore>() }> = RootSlot::new();
static PROFILE_SLOT: RootSlot<{ size_of::<PlugProfile>() }> = RootSlot::new();
static APP_SLOT: RootSlot<{ size_of::<PlugApp>() }> = RootSlot::new();
/// The root future's type is unnameable, so its size is fixed here and
/// [`place`] proves at compile time that it fits without waste.
static FUTURE_SLOT: RootSlot<FUTURE_SLOT_BYTES> = RootSlot::new();
const FUTURE_SLOT_BYTES: usize = 3_712;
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

    /// The same for a flash chip this firmware cannot store in. No reset: every
    /// start may write the chip's lock bits once.
    fn stop(&self, stop: FlashStop) -> ! {
        board::set_relay(&self.relay, false);
        let mut now_ms = 0;
        loop {
            board::set_led(&self.led, stop.led_on(now_ms));
            timer::sleep_ticks(timer::ms(16));
            now_ms = now_ms.wrapping_add(16);
        }
    }
}

/// From here on nothing writes outside `writable`. Then open it, if the stock
/// firmware has left it locked: with the relay open and before anything runs,
/// the one moment for this.
#[inline(never)]
fn prepare_flash(writable: FlashRegion, outputs: &StartupOutputs) {
    let range = writable.start..writable.end;
    if limit_writes(range.clone()).is_err() {
        outputs.fail()
    }
    match make_writable(range, true) {
        Ok(FlashLock::Fits | FlashLock::Opened) => {}
        Ok(FlashLock::UnknownChip(_)) => outputs.stop(FlashStop::UnknownChip),
        Ok(FlashLock::Refused | FlashLock::Locked) => outputs.stop(FlashStop::Locked),
        // The supply is low, or cannot be measured.
        Err(_) => outputs.fail(),
    }
}

#[inline(never)]
fn build_profile() -> &'static mut PlugProfile {
    let plug = ZigbeePlug::new(SmartPlugReporting::default());
    place(&PROFILE_SLOT, plug.into_device_profile(ENDPOINT))
}

#[inline(never)]
fn open_gp_store(partition: GpProxyPartition) -> (&'static GpSectors, &'static mut GpStore) {
    let moments = AllowedMoments(TlsrLocalControl);
    let sectors = storage::gp_proxy_sectors(partition, product::PRODUCT.flash, moments);
    let sectors: &'static GpSectors = place(&GP_SECTORS_SLOT, sectors);
    let store = Prepared::new(storage::gp_proxy_store(sectors));
    (sectors, place(&GP_STORE_SLOT, store))
}

#[inline(never)]
fn open_security_store(partition: SecurityPartition) -> &'static mut SecurityStore {
    place(
        &SECURITY_SLOT,
        Prepared::new(storage::security_store(
            partition,
            product::PRODUCT.flash,
            AllowedMoments(TlsrLocalControl),
        )),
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
        .manufacturer(zigbee_plug_hardware::MANUFACTURER)
        .model(product::PRODUCT.model)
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
///
/// The control interrupt runs already, so every failure here ends in
/// [`local_control::enter_fault`].
#[inline(never)]
fn build_app(
    node: PlugNode,
    children: ChildTablePartition,
    gp_store: &'static mut GpStore,
    meter: Bl0942Meter,
) -> &'static mut PlugApp {
    let layout = product::PRODUCT.flash;
    let moments = AllowedMoments(TlsrLocalControl);
    let mut children = Prepared::new(storage::child_table_store(children, layout, moments));
    children.locate();
    let Ok(mut router) = ParentRouterApp::new(
        node,
        PersistentChildren::new(children),
        &ROUTER_POLICY,
        RouterParts::new(
            PlugStatus::new(TlsrLocalControl),
            PlugSupervisor,
            NoDiagnostics,
        ),
    ) else {
        local_control::enter_fault()
    };
    router.set_green_power_store(gp_store);
    place(
        &APP_SLOT,
        PlugRouterApp::new(router, meter, TlsrClock::new()),
    )
}

pub fn run() -> ! {
    stack_guard::arm();
    let future = init();
    // The root future lives in `FUTURE_SLOT` and never moves once pinned.
    match tlsr8258_rt::block_on_pinned(future) {}
}

#[inline(never)]
fn init() -> Pin<&'static mut impl Future<Output = Infallible>> {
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
    timer::init();
    let gpio_ready = resources.initialize_safe().is_ok();

    let board::BoardResources {
        relay,
        led,
        button,
        metering,
        flash,
        aes,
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

    prepare_flash(layout.writable(), &outputs);

    let profile = build_profile();
    // Hardware AES is installed before any key material is touched below.
    let device = build_device(ieee_address, aes, &outputs, profile);

    let Partitions {
        children,
        gp_proxy,
        app_nv,
        security,
        ..
    } = split_onboard_flash(flash);
    let (Some(uart), Some(meter), Some(cause)) = (
        meter::metering_uart(metering, uart),
        Bl0942Meter::new(),
        local_control::startup_cause(),
    ) else {
        outputs.fail()
    };
    // Protection, metering, button and watchdog run from here on, before the
    // network can block. The radio driver exists already, as they require.
    let StartupOutputs { relay, led } = outputs;
    local_control::init(
        relay,
        led,
        button,
        uart,
        storage::plug_state(app_nv, layout),
        cause,
    );

    let security = open_security_store(security);
    if device
        .reset_security_state_if_identity_changed(security, ieee_address)
        .is_err()
    {
        local_control::enter_fault()
    }
    security.locate();
    let (gp_sectors, gp_store) = open_gp_store(gp_proxy);
    gp_store.locate();
    let node = ZigbeeNode::new(device, security, profile);
    let app = build_app(node, children, gp_store, meter);

    let future = place(&FUTURE_SLOT, drive(app, gp_sectors));
    // SAFETY: `future` is the only reference into `FUTURE_SLOT`, which is
    // `'static` and never reused, so the value can never move again.
    unsafe { Pin::new_unchecked(future) }
}

/// Run the plug. After the first fatal error the relay opens, and the plug
/// restarts after a pause ([`PlugRouterApp::fatal`]).
async fn drive(app: &'static mut PlugApp, gp_sectors: &'static GpSectors) -> Infallible {
    let error = match app.initialize().await {
        Err(error) => error,
        Ok(()) => loop {
            if let Err(error) = app.step().await {
                break error;
            }
            // The app prepares its other journals. It does not see this one.
            gp_sectors.prepare();
            stack_guard::check();
        },
    };
    app.fatal(error).await
}
