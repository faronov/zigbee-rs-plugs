//! The plug as a Green Power Proxy Basic with durable APS tables.

#[path = "../../../plug-controller/tests/common/mod.rs"]
mod common;

use core::future::Future;
use core::task::{Context, Poll, Waker};

use common::{Flash, Nor};
use plug_router_app::{
    LocalControl, MeterService, PlugClock, PlugRouterApp, PlugRouterError, PlugStatus,
    declare_green_power_endpoint,
};
use router_app::{
    NoDiagnostics, NoSupervisor, ParentRouterApp, PersistentApsTables, PersistentChildren,
    RouterAppError, RouterParts, RouterPolicy,
};
use zigbee_mac::mock::MockMac;
use zigbee_plug_controller::ControlService;
use zigbee_plug_core::{ElectricalSample, ProtectionConfig, StartupCause};
use zigbee_plug_profile::ZigbeePlug;
use zigbee_runtime::ZigbeeDevice;
use zigbee_runtime::aps_table_store::RamApsTableStore;
use zigbee_runtime::child_store::RamChildTableStore;
use zigbee_runtime::gp_store::RamGpProxyStore;
use zigbee_runtime::node::ZigbeeNode;
use zigbee_runtime::profile::{ApplicationProfile, DeviceProfile, SmartPlugReporting};
use zigbee_runtime::role::Router;
use zigbee_runtime::security_store::RamSecurityStateStore;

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
