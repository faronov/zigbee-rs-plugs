//! The plug as a Green Power Proxy Basic with durable APS tables.

use core::cell::Cell;
use core::future::Future;
use core::task::{Context, Poll, Waker};

use plug_router_app::{
    LocalControl, LocalRelaySelection, MeterFault, MeterService, MeterServiceOutcome, PlugClock,
    PlugRouterApp, PlugRouterError, PlugStatus, RelayCommand, declare_green_power_endpoint,
};
use router_app::{
    NoDiagnostics, NoSupervisor, ParentRouterApp, PersistentApsTables, PersistentChildren,
    RouterAppError, RouterParts, RouterPolicy,
};
use zigbee_mac::mock::MockMac;
use zigbee_plug_controller::{NetworkStatus, PlugController};
use zigbee_plug_core::{PlugSettings, ProtectionConfig};
use zigbee_plug_profile::ZigbeePlug;
use zigbee_runtime::ZigbeeDevice;
use zigbee_runtime::aps_table_store::RamApsTableStore;
use zigbee_runtime::child_store::RamChildTableStore;
use zigbee_runtime::gp_store::RamGpProxyStore;
use zigbee_runtime::node::ZigbeeNode;
use zigbee_runtime::nv_storage::RamNvStorage;
use zigbee_runtime::profile::{ApplicationProfile, DeviceProfile, SmartPlugReporting};
use zigbee_runtime::role::Router;
use zigbee_runtime::security_store::RamSecurityStateStore;

static POLICY: RouterPolicy = RouterPolicy::DEFAULT;

struct IdleLocal;

impl LocalControl for IdleLocal {
    fn set_network_status(&mut self, _: NetworkStatus) {}
    fn take_local_selection(&mut self, _: &mut u32) -> Option<LocalRelaySelection> {
        None
    }
    fn acknowledge_local_selection(&mut self, _: u32) {}
    fn take_clear_trip_requested(&mut self) -> bool {
        false
    }
    fn take_factory_reset_requested(&mut self) -> bool {
        false
    }
    fn set_commissioned(&mut self, _: bool) {}
    fn note_safety_pass(&mut self) {}
    fn take_commissioning_requested(&mut self) -> bool {
        false
    }
    fn take_meter_timeout(&mut self) -> Option<MeterFault> {
        None
    }
    fn arm_meter_timeout(&mut self, _: u32, _: MeterFault) {}
    fn disarm_meter_timeout(&mut self) {}
    fn release_meter_timeout_inhibit(&mut self) {}
    fn release_factory_reset_inhibit(&mut self) {}
    fn apply_relay(&mut self, _: RelayCommand) {}
    fn force_relay_off_sync(&mut self) {}
}

struct IdleMeter;

impl MeterService for IdleMeter {
    fn restore_energy_uwh(&mut self, _: u64) {}
    fn total_energy_uwh(&self) -> u64 {
        0
    }
    fn service(&mut self, _: u32) -> MeterServiceOutcome {
        MeterServiceOutcome::Idle
    }
}

struct TestClock(Cell<u32>);

impl PlugClock for TestClock {
    fn now_ms(&mut self) -> u32 {
        self.0.get()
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
    ZigbeePlug::new(SmartPlugReporting::default())
        .unwrap()
        .into_device_profile(1)
}

fn plug_device(profile: &DeviceProfile<ZigbeePlug>) -> ZigbeeDevice<MockMac, Router> {
    let mut mac = MockMac::new([0x11; 8]);
    mac.set_rx_delay_us(u32::MAX);
    let builder = ZigbeeDevice::builder(mac).endpoint(
        profile.endpoint(),
        profile.profile_id(),
        profile.device_id(),
        |endpoint| profile.configure_endpoint(endpoint),
    );
    declare_green_power_endpoint(builder).build_router()
}

#[test]
fn the_plug_declares_the_proxy_basic_endpoint() {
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
            RouterParts::new(PlugStatus::new(IdleLocal), NoSupervisor, NoDiagnostics),
        )
        .unwrap();
        if attach_store {
            router.set_green_power_store(&mut proxy_table);
        }
        let controller =
            PlugController::new(PlugSettings::default(), ProtectionConfig::DEFAULT, 30);
        let mut app = PlugRouterApp::new(
            router,
            controller,
            IdleMeter,
            RamNvStorage::new(),
            TestClock(Cell::new(0)),
        )
        .unwrap();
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
