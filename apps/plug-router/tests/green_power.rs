//! The plug as a Green Power Proxy Basic with durable APS tables.

#[path = "../../../plug-controller/tests/common/mod.rs"]
mod common;
mod moments;

use std::cell::RefCell;
use std::rc::Rc;

use core::future::Future;
use core::task::{Context, Poll, Waker};

use common::{ByteFlash, Flash, Glitch, Nor, Plug};
use moments::{Heater, SECTOR_B, load};
use plug_router_app::{
    LocalControl, MeterService, PlugClock, PlugRouterApp, PlugRouterError, PlugStatus, Prepared,
};
use router_app::{
    NoDiagnostics, NoSupervisor, ParentRouterApp, PersistentApsTables, PersistentChildren,
    RouterAppError, RouterParts, RouterPolicy,
};
use zigbee_gp::proxy::ProxyEntry;
use zigbee_gp::types::GpdId;
use zigbee_mac::mock::MockMac;
use zigbee_plug_controller::{ControlService, Sectors};
use zigbee_plug_core::{ElectricalSample, ProtectionConfig, StartupCause};
use zigbee_plug_profile::ZigbeePlug;
use zigbee_runtime::ZigbeeDevice;
use zigbee_runtime::aps_table_store::RamApsTableStore;
use zigbee_runtime::child_store::RamChildTableStore;
use zigbee_runtime::gp_store::{
    GpProxyJournal, GpProxyStore, GpStoreError, PersistentGpProxyTable, RamGpProxyStore,
};
use zigbee_runtime::node::ZigbeeNode;
use zigbee_runtime::profile::{ApplicationProfile, DeviceProfile, SmartPlugReporting};
use zigbee_runtime::role::Router;
use zigbee_runtime::security_store::{
    PersistentSecurityState, RamSecurityStateStore, SecurityStateStore,
};

static POLICY: RouterPolicy = RouterPolicy::DEFAULT;

struct IdleLocal(ControlService<Flash>);

impl LocalControl for IdleLocal {
    type Flash = Flash;

    fn with_control<R>(&mut self, f: impl FnOnce(&mut ControlService<Flash>, u32) -> R) -> R {
        f(&mut self.0, 0)
    }
}

struct IdleMeter;

impl MeterService for IdleMeter {
    fn restore_energy_uwh(&mut self, _: u64) {}
    fn total_energy_uwh(&self) -> u64 {
        0
    }
    fn take_sample(&mut self) -> Option<ElectricalSample> {
        None
    }
}

struct StoppedClock;

impl PlugClock for StoppedClock {
    fn now_ms(&mut self) -> u32 {
        0
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut context = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

fn plug_profile() -> DeviceProfile<ZigbeePlug> {
    ZigbeePlug::new(SmartPlugReporting::default()).into_device_profile(1)
}

fn plug_device(profile: &DeviceProfile<ZigbeePlug>) -> ZigbeeDevice<MockMac, Router> {
    let mut mac = MockMac::new([0x11; 8]);
    mac.set_rx_delay_us(u32::MAX);
    ZigbeeDevice::builder(mac)
        .endpoint(
            profile.endpoint(),
            profile.profile_id(),
            profile.device_id(),
            |endpoint| profile.configure_endpoint(endpoint),
        )
        .build_router()
}

/// The core declares endpoint 242; the plug has no code of its own for it.
#[test]
fn the_plug_lists_the_proxy_basic_endpoint() {
    let profile = plug_profile();
    let device = plug_device(&profile);
    let zdo = device.bdb().zdo();
    let endpoints: Vec<u8> = zdo.endpoints().iter().map(|ep| ep.endpoint).collect();
    assert_eq!(endpoints, [1, 242]);
    let proxy = zdo.find_endpoint(242).unwrap();
    assert_eq!((proxy.profile_id, proxy.device_id), (0xA1E0, 0x0061));
    assert!(proxy.input_clusters.is_empty());
    assert_eq!(proxy.output_clusters.as_slice(), &[0x0021]);
}

/// The Proxy Table must survive a power cut, so a composition root that
/// forgets its store must fail at startup instead of running without one.
#[test]
fn the_proxy_table_store_is_mandatory() {
    for attach_store in [false, true] {
        let mut profile = plug_profile();
        let mut device = plug_device(&profile);
        let mut security = RamSecurityStateStore::new();
        let mut proxy_table = RamGpProxyStore::new();
        let mut router = ParentRouterApp::new_with_aps_tables(
            ZigbeeNode::new(&mut device, &mut security, &mut profile),
            PersistentChildren::new(RamChildTableStore::new()),
            PersistentApsTables::new(RamApsTableStore::new()),
            &POLICY,
            RouterParts::new(
                PlugStatus::new(IdleLocal(
                    ControlService::start(
                        ProtectionConfig::DEFAULT,
                        Flash::new(Nor::new()),
                        StartupCause::PowerOn,
                        0,
                    )
                    .unwrap(),
                )),
                NoSupervisor,
                NoDiagnostics,
            ),
        )
        .unwrap();
        if attach_store {
            router.set_green_power_store(&mut proxy_table);
        }
        let mut app = PlugRouterApp::new(router, IdleMeter, StoppedClock);
        let expected = if attach_store {
            Ok(())
        } else {
            Err(PlugRouterError::Router(
                RouterAppError::GreenPowerStoreMissing,
            ))
        };
        assert_eq!(block_on(app.initialize()), expected);
    }
}

/// The state of a router that is in a network already.
fn commissioned() -> RamSecurityStateStore {
    let mut state = PersistentSecurityState::empty();
    state.commissioned = true;
    state.extended_pan_id = [0x33; 8];
    state.pan_id = 0x1A62;
    state.short_address = 0x1234;
    state.ieee_address = [0x11; 8];
    state.channel = 15;
    state.depth = 1;
    state.update_id_valid = true;
    state.network_key = [0xC7; 16];
    state.global_counter_limit = 0x400;
    state.tclk_present = true;
    state.trust_center_address = [0x22; 8];
    state.trust_center_link_key = [0x5A; 16];
    state.tclk_counter_limit = 0x400;
    let mut store = RamSecurityStateStore::new();
    store.store(&state).unwrap();
    store
}

/// The control service of a plug that heats.
struct HeatingLocal(Rc<RefCell<Plug>>);

impl LocalControl for HeatingLocal {
    type Flash = Flash;

    fn with_control<R>(&mut self, f: impl FnOnce(&mut ControlService<Flash>, u32) -> R) -> R {
        let plug = &mut *self.0.borrow_mut();
        let now_ms = plug.now_ms;
        let result = f(&mut plug.service, now_ms);
        // The interrupt goes on while the main loop asks again and again.
        Heater::interrupt(plug);
        result
    }
}

fn pairing(number: u32) -> ProxyEntry {
    let mut entry = ProxyEntry::new(GpdId::SrcId(number));
    entry.derived_group = true;
    entry
}

/// How many pairings the next start finds.
fn stored_pairings(flash: &Flash) -> usize {
    let mut table = PersistentGpProxyTable::default();
    GpProxyJournal::<_>::new(ByteFlash(Flash::new(flash.content())), 0, SECTOR_B)
        .load_into(&mut table)
        .unwrap();
    table.len()
}

/// A plug in a network, with 12 A through the relay and a journal that needs an
/// erase for its next pairing. Then `change` the table or the network, and `run`
/// one step of the main loop. Returns what the step says.
fn step_with_full_sectors(
    flash: &Flash,
    change: impl FnOnce(&mut ZigbeeDevice<MockMac, Router>, &Rc<RefCell<Plug>>),
) -> Result<(), PlugRouterError> {
    let mut plug = Plug::on_for(5_000);
    plug.meter = load(12_000);
    plug.run(1_000);
    let heater = Heater::new(plug);
    let sectors = Sectors::new(ByteFlash(flash.clone()), heater.clone());
    let mut store = Prepared::new(GpProxyJournal::<_>::new(&sectors, 0, SECTOR_B));
    for number in 0..8 {
        store
            .store(&PersistentGpProxyTable::capture([0x33; 8], &[pairing(number)]).unwrap())
            .unwrap();
    }

    let mut profile = plug_profile();
    let mut device = plug_device(&profile);
    let mut security = commissioned();
    let mut router = ParentRouterApp::new_with_aps_tables(
        ZigbeeNode::new(&mut device, &mut security, &mut profile),
        PersistentChildren::new(RamChildTableStore::new()),
        PersistentApsTables::new(RamApsTableStore::new()),
        &POLICY,
        RouterParts::new(
            PlugStatus::new(HeatingLocal(heater.plug.clone())),
            NoSupervisor,
            NoDiagnostics,
        ),
    )
    .unwrap();
    router.set_green_power_store(&mut store);
    let mut app = PlugRouterApp::new(router, IdleMeter, StoppedClock);
    block_on(app.initialize()).unwrap();
    assert_eq!(stored_pairings(flash), 1);
    assert!(heater.plug.borrow().relay_on());

    change(app.router_mut().node_mut().device_mut(), &heater.plug);
    block_on(app.step()).map(drop)
}

/// The step returns only when the pairing is in the flash, also at 12 A.
#[test]
fn a_new_pairing_is_stored_before_the_step_ends() {
    let flash = Flash::new(Nor::new());
    step_with_full_sectors(&flash, |device, _| {
        device.gp_proxy_mut().restore(pairing(100)).unwrap();
        device.gp_proxy_mut().mark_dirty();
    })
    .unwrap();
    assert_eq!(stored_pairings(&flash), 2);
}

/// Without the empty table in the flash, joining the same network again would
/// bring the old pairings back.
#[test]
fn a_factory_reset_goes_on_only_after_the_pairings_are_gone() {
    let flash = Flash::new(Nor::new());
    step_with_full_sectors(&flash, |_, plug| plug.borrow_mut().press(4_100)).unwrap();
    assert_eq!(stored_pairings(&flash), 0);

    let flash = Flash::new(Nor::new());
    let result = step_with_full_sectors(&flash, |_, plug| {
        plug.borrow_mut().press(4_100);
        flash.go_wrong(Glitch::Refused, 0, usize::MAX);
    });
    assert_eq!(
        result,
        Err(PlugRouterError::Router(RouterAppError::GreenPower(
            GpStoreError::Hardware
        )))
    );
}
