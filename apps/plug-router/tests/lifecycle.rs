use core::future::Future;
use core::task::{Context, Poll, Waker};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use plug_router_app::{
    APP_STATE_CHECKPOINT_INTERVAL_MS, AlwaysOnEndDevicePlugApp, LocalControl, MAX_WATCHDOG_RESETS,
    MeterService, NORMAL_RUNNING_MS, PlugClock, PlugRouterApp, PlugRouterError, PlugStatus,
    network_status_for_router,
};
use router_app::{
    AlwaysOnEndDeviceApp, DiagnosticEvent, Diagnostics, NoDiagnostics, NoSupervisor, NodeArchetype,
    ParentRouterApp, PersistentChildren, RouterParts, RouterPolicy, RouterStatus,
};
use zigbee_aps::PROFILE_HOME_AUTOMATION;
use zigbee_aps::frames::{ApsDeliveryMode, ApsFrameControl, ApsFrameType, ApsHeader};
use zigbee_mac::PlatformServices;
use zigbee_mac::mock::MockMac;
use zigbee_mac::primitives::{MacFrame, McpsDataIndication};
use zigbee_nwk::DeviceType;
use zigbee_nwk::frames::{NwkFrameControl, NwkFrameType, NwkHeader};
use zigbee_nwk::security::{NwkSecurity, NwkSecurityHeader};
use zigbee_plug_controller::{ControlService, NetworkStatus, Outputs};
use zigbee_plug_core::{
    ElectricalSample, Fault, PlugSettings, PlugStateRecord, ProtectionConfig, Reading,
    RetainedMark, StartupCause,
};
use zigbee_plug_profile::ZigbeePlug;
use zigbee_runtime::child_store::{
    ChildStoreError, ChildTableStore, PersistentChild, PersistentChildTable, RamChildTableStore,
};
use zigbee_runtime::event_loop::StackEvent;
use zigbee_runtime::node::ZigbeeNode;
use zigbee_runtime::nv_storage::{NvError, NvItemId, NvStorage, RamNvStorage};
use zigbee_runtime::power::PowerMode;
use zigbee_runtime::profile::{ApplicationProfile, DeviceProfile, SmartPlugReporting};
use zigbee_runtime::role::{EndDevice, Router};
use zigbee_runtime::security_store::{
    PersistentReplayCounter, PersistentSecurityState, RamSecurityStateStore,
    ReplayCounterTombstone, SecurityStateStore, SecurityStoreError,
};
use zigbee_runtime::{UserAction, ZigbeeDevice};
use zigbee_types::{MacAddress, PanId, ShortAddress};
use zigbee_zcl::ClusterDirection;
use zigbee_zcl::DeviceId;
use zigbee_zcl::clusters::Cluster;
use zigbee_zcl::clusters::basic::CMD_RESET_TO_FACTORY_DEFAULTS;
use zigbee_zcl::clusters::on_off::CMD_ON_WITH_TIMED_OFF;
use zigbee_zcl::frame::ZclFrame;

const LOCAL_IEEE: [u8; 8] = [0x11; 8];
const COORDINATOR_IEEE: [u8; 8] = [0xCC; 8];
const EXTENDED_PAN_ID: [u8; 8] = [0xBB; 8];
const NETWORK_KEY: [u8; 16] = [0x42; 16];
const PAN_ID: u16 = 0x1234;
const SHORT_ADDRESS: u16 = 0x5678;
const CHANNEL: u8 = 15;

static POLICY: RouterPolicy = RouterPolicy::DEFAULT;

type TestProfile = DeviceProfile<ZigbeePlug>;

fn block_on<F: Future>(future: F) -> F::Output {
    let mut context = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        std::thread::yield_now();
    }
}

fn profile() -> TestProfile {
    ZigbeePlug::new(SmartPlugReporting::default())
        .unwrap()
        .into_device_profile(1)
}

fn device(profile: &mut TestProfile) -> ZigbeeDevice<MockMac, Router> {
    let mut mac = MockMac::new(LOCAL_IEEE);
    mac.set_rx_delay_us(u32::MAX);
    ZigbeeDevice::builder(mac)
        .power_mode(PowerMode::AlwaysOn)
        .endpoint(
            profile.endpoint(),
            PROFILE_HOME_AUTOMATION,
            DeviceId::MAINS_POWER_OUTLET,
            |endpoint| profile.configure_endpoint(endpoint),
        )
        .build_router()
}

fn end_device(profile: &mut TestProfile) -> ZigbeeDevice<MockMac, EndDevice> {
    let mut mac = MockMac::new(LOCAL_IEEE);
    mac.set_rx_delay_us(u32::MAX);
    ZigbeeDevice::builder(mac)
        .device_type(DeviceType::EndDevice)
        .power_mode(PowerMode::AlwaysOn)
        .endpoint(
            profile.endpoint(),
            PROFILE_HOME_AUTOMATION,
            DeviceId::MAINS_POWER_OUTLET,
            |endpoint| profile.configure_endpoint(endpoint),
        )
        .build()
}

fn commissioned_state() -> PersistentSecurityState {
    let mut state = PersistentSecurityState::empty();
    state.commissioned = true;
    state.extended_pan_id = EXTENDED_PAN_ID;
    state.pan_id = PAN_ID;
    state.short_address = SHORT_ADDRESS;
    state.ieee_address = LOCAL_IEEE;
    state.channel = CHANNEL;
    state.depth = 1;
    state.parent_address = 0;
    state.update_id_valid = true;
    state.network_key = NETWORK_KEY;
    state.global_counter_limit = 0x400;
    state.tclk_present = true;
    state.trust_center_address = COORDINATOR_IEEE;
    state.trust_center_link_key = [0x5A; 16];
    state.tclk_counter_limit = 0x400;
    state
}

fn security_store() -> RamSecurityStateStore {
    let mut store = RamSecurityStateStore::new();
    store.store(&commissioned_state()).unwrap();
    store
}

/// The control interrupt, its hardware, and the clock.
struct World {
    control: ControlService,
    now_ms: u32,
    reading: Option<Reading>,
    pressed: bool,
    outputs: Outputs,
    order: Vec<&'static str>,
    diagnostics: Vec<DiagnosticEvent>,
}

#[derive(Clone)]
struct Shared(Rc<RefCell<World>>);

impl Shared {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(World {
            control: ControlService::new(ProtectionConfig::DEFAULT, 0),
            now_ms: 0,
            reading: Some(GOOD),
            pressed: false,
            outputs: Outputs {
                relay_on: false,
                led_on: false,
                feed_watchdog: true,
            },
            order: Vec::new(),
            diagnostics: Vec::new(),
        })))
    }

    /// Let the interrupt run while the main loop does not.
    fn run(&self, duration_ms: u32) {
        let world = &mut *self.0.borrow_mut();
        for _ in 0..duration_ms / 10 {
            world.now_ms += 10;
            if world.now_ms.is_multiple_of(1_000)
                && let Some(reading) = world.reading
            {
                world.control.guard_mut().on_reading(world.now_ms, reading);
            }
            world.outputs = world.control.tick(world.now_ms, world.pressed);
        }
    }

    fn press(&self, duration_ms: u32) {
        self.0.borrow_mut().pressed = true;
        self.run(duration_ms);
        self.0.borrow_mut().pressed = false;
        self.run(100);
    }

    fn set_reading(&self, reading: Option<Reading>) {
        self.0.borrow_mut().reading = reading;
    }

    fn relay_on(&self) -> bool {
        self.0.borrow().outputs.relay_on
    }

    fn fault(&self) -> Option<Fault> {
        self.0.borrow().control.guard().fault()
    }

    fn led_blinks(&self) -> bool {
        let first = self.0.borrow().outputs.led_on;
        (0..100).any(|_| {
            self.run(10);
            self.0.borrow().outputs.led_on != first
        })
    }

    fn clear_order(&self) {
        self.0.borrow_mut().order.clear();
    }

    fn log(&self, event: &'static str) {
        self.0.borrow_mut().order.push(event);
    }

    /// Position of the first `event`; panics if it never happened.
    fn position(&self, event: &str) -> usize {
        let world = self.0.borrow();
        world
            .order
            .iter()
            .position(|entry| *entry == event)
            .unwrap_or_else(|| panic!("no {event} in {:?}", world.order))
    }

    fn happened(&self, event: &str) -> bool {
        self.0.borrow().order.contains(&event)
    }

    fn steering_attempts(&self) -> usize {
        self.0
            .borrow()
            .diagnostics
            .iter()
            .filter(|event| matches!(event, DiagnosticEvent::CommissioningAttempt { .. }))
            .count()
    }

    /// What a watchdog reset leaves behind for the next start.
    fn watchdog_reset(&self) -> StartupCause {
        RetainedMark::startup_cause(RetainedMark::of(self.0.borrow().control.guard()).bytes())
    }
}

impl LocalControl for Shared {
    fn with_control<R>(&mut self, f: impl FnOnce(&mut ControlService, u32) -> R) -> R {
        let world = &mut *self.0.borrow_mut();
        let result = f(&mut world.control, world.now_ms);
        if world.outputs.relay_on && !world.control.guard().relay_on() {
            world.outputs.relay_on = false;
            world.order.push("relay-off");
        }
        result
    }
}

impl PlugClock for Shared {
    fn now_ms(&mut self) -> u32 {
        self.0.borrow().now_ms
    }
}

/// Captures the shared router's own lifecycle diagnostics so tests observe
/// commissioning decisions instead of inferring them from store traffic.
impl Diagnostics for Shared {
    fn record(&mut self, event: DiagnosticEvent) {
        self.0.borrow_mut().diagnostics.push(event);
    }
}

#[derive(Default)]
struct TestMeter {
    samples: VecDeque<ElectricalSample>,
    total_energy_uwh: u64,
}

impl MeterService for TestMeter {
    fn restore_energy_uwh(&mut self, total_uwh: u64) {
        self.total_energy_uwh = total_uwh;
    }

    fn total_energy_uwh(&self) -> u64 {
        self.total_energy_uwh
    }

    fn take_sample(&mut self) -> Option<ElectricalSample> {
        self.samples.pop_front()
    }
}

/// Flash of the application state. It outlives an app, like the real one.
#[derive(Clone)]
struct TestNv {
    record: Rc<RefCell<RamNvStorage>>,
    read_error: Option<NvError>,
    write_error: Option<NvError>,
    world: Shared,
}

/// Records security-state load/reset ordering while delegating durable
/// snapshot and replay-counter semantics to the runtime's RAM store.
struct OrderedPlugSecurityStore {
    inner: RamSecurityStateStore,
    reset_written: bool,
    order: Shared,
}

struct RecordingChildStore {
    table: Option<PersistentChildTable>,
    loads: u32,
    stores: u32,
    order: Shared,
}

impl RecordingChildStore {
    fn empty(order: Shared) -> Self {
        Self {
            table: None,
            loads: 0,
            stores: 0,
            order,
        }
    }

    fn with_table(order: Shared, table: PersistentChildTable) -> Self {
        Self {
            table: Some(table),
            ..Self::empty(order)
        }
    }
}

impl ChildTableStore for RecordingChildStore {
    fn load(&mut self) -> Result<Option<PersistentChildTable>, ChildStoreError> {
        self.loads = self.loads.wrapping_add(1);
        self.order.log("child-load");
        Ok(self.table.clone())
    }

    fn store(&mut self, table: &PersistentChildTable) -> Result<(), ChildStoreError> {
        table.validate()?;
        self.stores = self.stores.wrapping_add(1);
        self.order.log(if table.is_empty() {
            "child-clear"
        } else {
            "child-save"
        });
        self.table = Some(table.clone());
        Ok(())
    }
}

impl OrderedPlugSecurityStore {
    fn new(order: Shared) -> Self {
        Self {
            inner: RamSecurityStateStore::new(),
            reset_written: false,
            order,
        }
    }

    fn commissioned(order: Shared) -> Self {
        let mut store = Self::new(order);
        store.inner.store(&commissioned_state()).unwrap();
        store
    }
}

impl SecurityStateStore for OrderedPlugSecurityStore {
    fn load(&mut self) -> Result<Option<PersistentSecurityState>, SecurityStoreError> {
        self.order.log(if self.reset_written {
            "steering"
        } else {
            "security-load"
        });
        self.inner.load()
    }

    fn store(&mut self, state: &PersistentSecurityState) -> Result<(), SecurityStoreError> {
        self.inner.store(state)?;
        if !state.commissioned {
            self.order.log("security-reset");
            self.reset_written = true;
        }
        Ok(())
    }

    fn visit_replay_counters(
        &mut self,
        visitor: &mut dyn FnMut(PersistentReplayCounter),
    ) -> Result<(), SecurityStoreError> {
        self.inner.visit_replay_counters(visitor)
    }

    fn commit_replay_counter(
        &mut self,
        replay: PersistentReplayCounter,
    ) -> Result<(), SecurityStoreError> {
        self.inner.commit_replay_counter(replay)
    }

    fn tombstone_replay_counters(
        &mut self,
        tombstone: ReplayCounterTombstone,
    ) -> Result<(), SecurityStoreError> {
        self.inner.tombstone_replay_counters(tombstone)
    }
}

impl TestNv {
    fn new(world: &Shared) -> Self {
        Self {
            record: Rc::new(RefCell::new(RamNvStorage::new())),
            read_error: None,
            write_error: None,
            world: world.clone(),
        }
    }

    fn put(&self, bytes: &[u8]) {
        self.record
            .borrow_mut()
            .write(NvItemId::AppEndpoint1, bytes)
            .unwrap();
    }

    fn stored(&self) -> PlugStateRecord {
        let mut bytes = [0u8; PlugStateRecord::LEN];
        let length = self
            .record
            .borrow_mut()
            .read(NvItemId::AppEndpoint1, &mut bytes);
        assert_eq!(length, Ok(PlugStateRecord::LEN));
        PlugStateRecord::decode(bytes).unwrap()
    }
}

impl NvStorage for TestNv {
    fn read(&mut self, id: NvItemId, buf: &mut [u8]) -> Result<usize, NvError> {
        match self.read_error {
            Some(error) => Err(error),
            None => self.record.borrow_mut().read(id, buf),
        }
    }

    fn write(&mut self, id: NvItemId, data: &[u8]) -> Result<(), NvError> {
        if let Some(error) = self.write_error {
            return Err(error);
        }
        self.world.log("checkpoint");
        self.record.borrow_mut().write(id, data)
    }

    fn delete(&mut self, id: NvItemId) -> Result<(), NvError> {
        self.record.borrow_mut().delete(id)
    }

    fn exists(&mut self, id: NvItemId) -> Result<bool, NvError> {
        self.record.borrow_mut().exists(id)
    }

    fn item_length(&mut self, id: NvItemId) -> Result<usize, NvError> {
        self.record.borrow_mut().item_length(id)
    }

    fn compact(&mut self) -> Result<(), NvError> {
        self.record.borrow_mut().compact()
    }
}

const GOOD: Reading = Reading {
    voltage_mv: 230_000,
    current_ma: 1_000,
    active_power_mw: 200_000,
};
const OVERLOAD: Reading = Reading {
    current_ma: 20_000,
    ..GOOD
};
const WEAK_GRID: Reading = Reading {
    voltage_mv: 170_000,
    ..GOOD
};

fn child_table(extended_pan_id: [u8; 8]) -> PersistentChildTable {
    let mut table = PersistentChildTable::new(extended_pan_id);
    table
        .push(PersistentChild {
            ieee_address: [0x22; 8],
            short_address: 0x2345,
            rx_on_when_idle: false,
            security_capable: true,
            is_router: false,
            end_device_timeout: 8,
            removal_pending: false,
            removal_attempts: 0,
            reassignment_address: None,
            departure_pending: false,
        })
        .unwrap();
    table
}

fn basic_reset_frame() -> MacFrame {
    let zcl = ZclFrame::new_cluster_specific(
        0x42,
        CMD_RESET_TO_FACTORY_DEFAULTS,
        ClusterDirection::ClientToServer,
        true,
    );
    let mut zcl_bytes = [0u8; 16];
    let zcl_len = zcl.serialize(&mut zcl_bytes).unwrap();

    let aps_header = ApsHeader {
        frame_control: ApsFrameControl {
            frame_type: ApsFrameType::Data as u8,
            delivery_mode: ApsDeliveryMode::Unicast as u8,
            ack_request: true,
            ..Default::default()
        },
        dst_endpoint: Some(1),
        cluster_id: Some(zigbee_zcl::ClusterId::BASIC.0),
        profile_id: Some(PROFILE_HOME_AUTOMATION),
        src_endpoint: Some(1),
        aps_counter: 2,
        ..Default::default()
    };
    let mut aps = [0u8; 64];
    let aps_header_len = aps_header.serialize(&mut aps);
    aps[aps_header_len..aps_header_len + zcl_len].copy_from_slice(&zcl_bytes[..zcl_len]);
    let aps_len = aps_header_len + zcl_len;

    let nwk_header = NwkHeader {
        frame_control: NwkFrameControl {
            frame_type: NwkFrameType::Data as u8,
            protocol_version: 0x02,
            security: true,
            ..Default::default()
        },
        dst_addr: ShortAddress(SHORT_ADDRESS),
        src_addr: ShortAddress::COORDINATOR,
        radius: 5,
        seq_number: 2,
        dst_ieee: None,
        src_ieee: None,
        multicast_control: None,
        source_route: None,
    };
    let mut bytes = [0u8; 128];
    let nwk_header_len = nwk_header.serialize(&mut bytes);
    let security_header = NwkSecurityHeader {
        security_control: NwkSecurityHeader::ZIGBEE_DEFAULT,
        frame_counter: 2,
        source_address: COORDINATOR_IEEE,
        key_seq_number: 0,
    };
    let security_header_len = security_header.serialize(&mut bytes[nwk_header_len..]);
    let aad_len = nwk_header_len + security_header_len;
    let encrypted = NwkSecurity::new()
        .encrypt(
            &bytes[..aad_len],
            &aps[..aps_len],
            &NETWORK_KEY,
            &security_header,
        )
        .unwrap();
    bytes[aad_len..aad_len + encrypted.len()].copy_from_slice(&encrypted);
    bytes[nwk_header_len] &= !0x07;
    MacFrame::from_slice(&bytes[..aad_len + encrypted.len()]).unwrap()
}

fn mgmt_leave_frame(remove_children: bool, rejoin: bool) -> MacFrame {
    let aps_header = ApsHeader {
        frame_control: ApsFrameControl {
            frame_type: ApsFrameType::Data as u8,
            delivery_mode: ApsDeliveryMode::Unicast as u8,
            ..Default::default()
        },
        dst_endpoint: Some(0),
        cluster_id: Some(0x0034),
        profile_id: Some(0x0000),
        src_endpoint: Some(0),
        aps_counter: 3,
        ..Default::default()
    };
    let mut aps = [0u8; 64];
    let aps_header_len = aps_header.serialize(&mut aps);
    aps[aps_header_len] = 0x43;
    aps[aps_header_len + 9] = (u8::from(remove_children) << 6) | (u8::from(rejoin) << 7);
    let aps_len = aps_header_len + 10;

    let nwk_header = NwkHeader {
        frame_control: NwkFrameControl {
            frame_type: NwkFrameType::Data as u8,
            protocol_version: 0x02,
            security: true,
            ..Default::default()
        },
        dst_addr: ShortAddress(SHORT_ADDRESS),
        src_addr: ShortAddress::COORDINATOR,
        radius: 5,
        seq_number: 3,
        dst_ieee: None,
        src_ieee: None,
        multicast_control: None,
        source_route: None,
    };
    let mut bytes = [0u8; 128];
    let nwk_header_len = nwk_header.serialize(&mut bytes);
    let security_header = NwkSecurityHeader {
        security_control: NwkSecurityHeader::ZIGBEE_DEFAULT,
        frame_counter: 3,
        source_address: COORDINATOR_IEEE,
        key_seq_number: 0,
    };
    let security_header_len = security_header.serialize(&mut bytes[nwk_header_len..]);
    let aad_len = nwk_header_len + security_header_len;
    let encrypted = NwkSecurity::new()
        .encrypt(
            &bytes[..aad_len],
            &aps[..aps_len],
            &NETWORK_KEY,
            &security_header,
        )
        .unwrap();
    bytes[aad_len..aad_len + encrypted.len()].copy_from_slice(&encrypted);
    bytes[nwk_header_len] &= !0x07;
    MacFrame::from_slice(&bytes[..aad_len + encrypted.len()]).unwrap()
}

type TestApp<'a, S, C> =
    PlugRouterApp<'a, MockMac, S, C, Shared, NoSupervisor, Shared, TestMeter, TestNv, Shared>;

fn start<'a, S, C>(
    device: &'a mut ZigbeeDevice<MockMac, Router>,
    security: &'a mut S,
    profile: &'a mut TestProfile,
    children: C,
    world: &Shared,
    store: TestNv,
    cause: StartupCause,
) -> Result<TestApp<'a, S, C>, PlugRouterError>
where
    S: SecurityStateStore,
    C: ChildTableStore,
{
    let parent = ParentRouterApp::new(
        ZigbeeNode::new(device, security, profile),
        PersistentChildren::new(children),
        &POLICY,
        RouterParts::new(PlugStatus::new(world.clone()), NoSupervisor, world.clone()),
    )
    .unwrap();
    PlugRouterApp::new(
        parent,
        PlugSettings::default(),
        TestMeter::default(),
        store,
        world.clone(),
        cause,
    )
}

/// `let mut app` of a joined plug that has run for a few seconds.
macro_rules! joined_plug {
    ($app:ident, $world:ident, $store:ident) => {
        let $world = Shared::new();
        let $store = TestNv::new(&$world);
        let mut profile = profile();
        let mut device = device(&mut profile);
        let mut security = OrderedPlugSecurityStore::commissioned($world.clone());
        let children =
            RecordingChildStore::with_table($world.clone(), child_table(EXTENDED_PAN_ID));
        let mut $app = start(
            &mut device,
            &mut security,
            &mut profile,
            children,
            &$world,
            $store.clone(),
            StartupCause::PowerOn,
        )
        .unwrap();
        block_on($app.initialize()).unwrap();
        $world.run(3_000);
        block_on($app.step()).unwrap();
    };
}

/// One life of a plug: start, a few seconds of good readings, then `$body`.
/// The flash in `$store` carries over to the next life.
macro_rules! life {
    ($store:expr, $cause:expr, |$app:ident, $world:ident| $body:block) => {{
        let $world = Shared::new();
        let mut store = $store.clone();
        store.world = $world.clone();
        let mut profile = profile();
        let mut device = device(&mut profile);
        let mut security = OrderedPlugSecurityStore::commissioned($world.clone());
        let mut $app = start(
            &mut device,
            &mut security,
            &mut profile,
            RamChildTableStore::new(),
            &$world,
            store,
            $cause,
        )
        .unwrap();
        block_on($app.initialize()).unwrap();
        $world.run(3_000);
        block_on($app.step()).unwrap();
        $body
    }};
}

fn attribute_on<S: SecurityStateStore, C: ChildTableStore>(app: &TestApp<'_, S, C>) -> bool {
    app.router().node().profile().component().is_on()
}

/// A command from the network, as the ZCL dispatcher leaves it.
fn command<S: SecurityStateStore, C: ChildTableStore>(app: &mut TestApp<'_, S, C>, on: bool) {
    app.router_mut()
        .node_mut()
        .profile_mut()
        .component_mut()
        .local_set_on(on);
}

fn deliver<S: SecurityStateStore, C: ChildTableStore>(
    app: &mut TestApp<'_, S, C>,
    frame: MacFrame,
) {
    let mac = app.router_mut().node_mut().device_mut().mac_mut();
    mac.set_rx_delay_us(0);
    mac.enqueue_rx(McpsDataIndication {
        src_address: MacAddress::Short(PanId(PAN_ID), ShortAddress::COORDINATOR),
        dst_address: MacAddress::Short(PanId(PAN_ID), ShortAddress(SHORT_ADDRESS)),
        lqi: 220,
        payload: frame,
        security_use: false,
    });
}

fn wait_for_join_retry<S: SecurityStateStore, C: ChildTableStore>(app: &mut TestApp<'_, S, C>) {
    let mac = app.router_mut().node_mut().device_mut().mac_mut();
    block_on(mac.delay_micros(POLICY.join_retry_max_ms * 1_000));
}

fn watchdog() -> StartupCause {
    StartupCause::WatchdogReset {
        fault: None,
        at_risk: false,
    }
}

#[test]
fn router_status_maps_to_the_indicator() {
    let archetype = NodeArchetype::ParentRouter;
    for status in [
        RouterStatus::Starting { archetype },
        RouterStatus::Commissioning {
            archetype,
            attempt: 1,
        },
        RouterStatus::Rejoining {
            archetype,
            failures: 1,
        },
        RouterStatus::Recommissioning {
            archetype,
            attempt: 2,
            retry_in_ms: 1_000,
        },
        RouterStatus::Resetting { archetype },
    ] {
        assert_eq!(network_status_for_router(status), NetworkStatus::Searching);
    }
    assert_eq!(
        network_status_for_router(RouterStatus::Online {
            archetype,
            short_address: SHORT_ADDRESS,
            identifying: false,
        }),
        NetworkStatus::Joined
    );
    assert_eq!(
        network_status_for_router(RouterStatus::Fault { archetype }),
        NetworkStatus::Fault
    );
}

// --- Switching --------------------------------------------------------------

#[test]
fn network_commands_and_presses_keep_relay_and_attribute_equal() {
    joined_plug!(app, world, store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    assert!(world.relay_on());
    assert!(store.stored().relay_on);

    world.press(100);
    assert!(!world.relay_on());
    block_on(app.step()).unwrap();
    assert!(!attribute_on(&app));
    assert!(!store.stored().relay_on);

    world.press(100);
    assert!(world.relay_on());
    block_on(app.step()).unwrap();
    assert!(attribute_on(&app));

    command(&mut app, false);
    block_on(app.step()).unwrap();
    assert!(!world.relay_on(), "Off does not wait for the interrupt");
}

#[test]
fn an_unpaired_plug_switches_locally_and_pairs_by_itself_at_first_power_up() {
    let world = Shared::new();
    let mut profile = profile();
    let mut device = device(&mut profile);
    let mut security = OrderedPlugSecurityStore::new(world.clone());
    let mut app = start(
        &mut device,
        &mut security,
        &mut profile,
        RamChildTableStore::new(),
        &world,
        TestNv::new(&world),
        StartupCause::PowerOn,
    )
    .unwrap();
    block_on(app.initialize()).unwrap();
    block_on(app.step()).unwrap();
    assert!(world.steering_attempts() >= 1, "nobody pressed anything");
    assert!(!app.router().node().device().is_joined());
    world.run(3_000);
    assert!(world.led_blinks());

    // A short press switches, also through a search that blocks for longer
    // than the meter timeout, and does not start another search.
    let attempts = world.steering_attempts();
    world.press(100);
    assert!(world.relay_on());
    world.run(40_000);
    assert!(world.relay_on());
    assert_eq!(world.fault(), None);
    block_on(app.step()).unwrap();
    assert!(attribute_on(&app));
    assert_eq!(world.steering_attempts(), attempts);

    // The same limits apply.
    world.set_reading(Some(OVERLOAD));
    world.run(7_000);
    assert!(!world.relay_on());
    assert_eq!(world.fault(), Some(Fault::OverCurrent));
}

#[test]
fn a_plug_that_lost_its_network_still_switches_locally() {
    joined_plug!(app, world, _store);
    // Leave with rejoin, and nobody answers the rejoin.
    deliver(&mut app, mgmt_leave_frame(false, true));
    for _ in 0..3 {
        block_on(app.step()).unwrap();
    }
    assert!(app.router().node().device().secure_rejoin_pending());
    world.run(3_000);
    world.press(100);
    assert!(world.relay_on());
    block_on(app.step()).unwrap();
    assert!(attribute_on(&app));
    assert!(app.router().node().device().secure_rejoin_pending());
}

#[test]
fn on_with_timed_off_ends_in_the_relay() {
    joined_plug!(app, world, _store);
    app.router_mut()
        .node_mut()
        .profile_mut()
        .component_mut()
        .inner_mut()
        .on_off_mut()
        .handle_command(CMD_ON_WITH_TIMED_OFF, &[0x00, 0x03, 0x00, 0x05, 0x00])
        .unwrap();
    block_on(app.step()).unwrap();
    world.run(10);
    assert!(world.relay_on());

    // One late step consumes all elapsed 100 ms ticks.
    world.run(400);
    block_on(app.step()).unwrap();
    assert!(!attribute_on(&app));
    assert!(!world.relay_on());
}

#[test]
fn samples_reach_the_clusters() {
    joined_plug!(app, _world, _store);
    let sample = ElectricalSample {
        voltage_mv: 230_000,
        current_ma: 1_000,
        active_power_mw: 200_000,
        frequency_millihz: Some(50_000),
        total_energy_uwh: 5_000_000,
    };
    app.meter_mut().samples.push_back(sample);
    assert_eq!(block_on(app.step()).unwrap().sample, Some(sample));
    let plug = app.router().node().profile().component();
    assert_eq!(plug.inner().total_energy_delivered_wh(), Some(5));
    assert_eq!(block_on(app.step()).unwrap().sample, None);
}

// --- Trips and restarts -----------------------------------------------------

#[test]
fn a_trip_is_stored_before_the_network_step_and_vetoes_every_on() {
    joined_plug!(app, world, store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(1_000);
    assert!(world.relay_on());

    world.set_reading(Some(OVERLOAD));
    world.run(7_000);
    assert!(!world.relay_on());

    // A Leave makes the network step reset the security store, which shows
    // where that step runs.
    deliver(&mut app, mgmt_leave_frame(false, false));
    world.clear_order();
    let outcome = block_on(app.step()).unwrap();
    assert_eq!(outcome.fault, Some(Fault::OverCurrent));
    assert!(world.position("checkpoint") < world.position("security-reset"));
    let stored = store.stored();
    assert_eq!(stored.safety.fault, Some(Fault::OverCurrent));
    assert!(!stored.relay_on);
    assert!(!attribute_on(&app));

    world.set_reading(Some(GOOD));
    world.run(5_000);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10_000);
    assert!(!world.relay_on());
    assert!(!attribute_on(&app));
}

#[test]
fn a_latched_trip_survives_power_cycles_until_the_button_is_pressed() {
    let world = Shared::new();
    let store = TestNv::new(&world);
    life!(store, StartupCause::PowerOn, |app, world| {
        command(&mut app, true);
        block_on(app.step()).unwrap();
        world.run(1_000);
        world.set_reading(Some(OVERLOAD));
        world.run(7_000);
        block_on(app.step()).unwrap();
    });
    for cause in [StartupCause::PowerOn, watchdog(), StartupCause::PowerOn] {
        life!(store, cause, |app, world| {
            assert_eq!(app.fault(), Some(Fault::OverCurrent));
            command(&mut app, true);
            block_on(app.step()).unwrap();
            world.run(20_000);
            assert!(!world.relay_on());
        });
    }
    life!(store, StartupCause::PowerOn, |app, world| {
        world.press(100);
        assert_eq!(world.fault(), None);
        assert!(!world.relay_on(), "acknowledging does not switch on");
        block_on(app.step()).unwrap();
    });
    life!(store, StartupCause::PowerOn, |app, world| {
        assert_eq!(app.fault(), None);
        command(&mut app, true);
        block_on(app.step()).unwrap();
        world.run(10);
        assert!(world.relay_on());
    });
}

#[test]
fn the_previous_state_returns_only_after_consistent_readings() {
    let world = Shared::new();
    let store = TestNv::new(&world);
    life!(store, StartupCause::PowerOn, |app, world| {
        command(&mut app, true);
        block_on(app.step()).unwrap();
        world.run(10);
        assert!(world.relay_on());
    });
    for cause in [StartupCause::PowerOn, watchdog()] {
        let world = Shared::new();
        let mut store = store.clone();
        store.world = world.clone();
        let mut profile = profile();
        let mut device = device(&mut profile);
        let mut security = security_store();
        let mut app = start(
            &mut device,
            &mut security,
            &mut profile,
            RamChildTableStore::new(),
            &world,
            store.clone(),
            cause,
        )
        .unwrap();
        assert!(attribute_on(&app));
        assert!(!world.relay_on());
        block_on(app.initialize()).unwrap();
        world.run(2_990);
        assert!(!world.relay_on(), "{cause:?}");
        world.run(10);
        assert!(world.relay_on());
        assert!(store.stored().relay_on);
    }
}

#[test]
fn a_restore_waits_for_a_weak_grid_to_recover() {
    let world = Shared::new();
    let store = TestNv::new(&world);
    life!(store, StartupCause::PowerOn, |app, world| {
        command(&mut app, true);
        block_on(app.step()).unwrap();
        world.run(1_000);
        // The supply sags for a moment before it fails.
        world.set_reading(Some(WEAK_GRID));
        world.run(2_000);
        block_on(app.step()).unwrap();
    });
    let world = Shared::new();
    world.set_reading(Some(WEAK_GRID));
    let mut store = store.clone();
    store.world = world.clone();
    let mut profile = profile();
    let mut device = device(&mut profile);
    let mut security = security_store();
    let mut app = start(
        &mut device,
        &mut security,
        &mut profile,
        RamChildTableStore::new(),
        &world,
        store,
        StartupCause::PowerOn,
    )
    .unwrap();
    block_on(app.initialize()).unwrap();
    world.run(120_000);
    assert!(!world.relay_on());
    assert_eq!(world.fault(), None);
    world.set_reading(Some(GOOD));
    world.run(3_000);
    assert!(world.relay_on());
}

#[test]
fn losing_power_or_the_main_loop_during_an_overload_keeps_the_relay_off() {
    // The main loop stored the risk, then the power failed.
    let world = Shared::new();
    let store = TestNv::new(&world);
    life!(store, StartupCause::PowerOn, |app, world| {
        command(&mut app, true);
        block_on(app.step()).unwrap();
        world.run(1_000);
        world.set_reading(Some(OVERLOAD));
        world.run(2_000);
        assert!(world.relay_on());
        world.clear_order();
        block_on(app.step()).unwrap();
        assert!(store.stored().safety.at_risk);
    });
    life!(store, StartupCause::PowerOn, |app, world| {
        assert_eq!(app.fault(), Some(Fault::InterruptedViolation));
        world.run(20_000);
        assert!(!world.relay_on());
    });

    // The main loop hung before it could store anything: the interrupt's own
    // mark carries the risk, or the trip, across the watchdog reset.
    for (overload_ms, fault) in [
        (2_000, Fault::InterruptedViolation),
        (8_000, Fault::OverCurrent),
    ] {
        let store = TestNv::new(&world);
        let cause = life!(store, StartupCause::PowerOn, |app, world| {
            command(&mut app, true);
            block_on(app.step()).unwrap();
            world.run(1_000);
            world.set_reading(Some(OVERLOAD));
            world.run(overload_ms);
            world.watchdog_reset()
        });
        assert!(store.stored().relay_on);
        life!(store, cause, |app, world| {
            assert_eq!(app.fault(), Some(fault));
            assert!(!world.relay_on());
        });
        assert_eq!(store.stored().safety.fault, Some(fault));
    }
}

#[test]
fn a_third_watchdog_reset_without_an_hour_between_keeps_the_relay_off() {
    let world = Shared::new();
    let store = TestNv::new(&world);
    life!(store, StartupCause::PowerOn, |app, world| {
        command(&mut app, true);
        block_on(app.step()).unwrap();
        world.run(10);
    });
    for resets in 1..MAX_WATCHDOG_RESETS {
        life!(store, watchdog(), |app, world| {
            assert!(world.relay_on(), "reset {resets}");
            assert_eq!(app.fault(), None);
        });
        assert_eq!(store.stored().safety.watchdog_resets, resets);
        // A power cycle neither counts nor forgives.
        life!(store, StartupCause::PowerOn, |_app, world| {
            assert!(world.relay_on());
        });
    }
    life!(store, watchdog(), |app, world| {
        assert_eq!(app.fault(), Some(Fault::RepeatedResets));
        world.run(20_000);
        assert!(!world.relay_on());
    });
    life!(store, StartupCause::PowerOn, |app, world| {
        assert_eq!(app.fault(), Some(Fault::RepeatedResets));
        world.press(100);
        block_on(app.step()).unwrap();
        assert_eq!(app.fault(), None);
    });
    assert_eq!(store.stored().safety.watchdog_resets, 0);
}

#[test]
fn an_hour_of_normal_running_forgives_watchdog_resets() {
    let world = Shared::new();
    let store = TestNv::new(&world);
    life!(store, watchdog(), |app, world| {
        assert_eq!(store.stored().safety.watchdog_resets, 1);
        world.run(NORMAL_RUNNING_MS - 4_000);
        block_on(app.step()).unwrap();
        assert_eq!(store.stored().safety.watchdog_resets, 1);
        world.run(1_000);
        block_on(app.step()).unwrap();
        assert_eq!(store.stored().safety.watchdog_resets, 0);
    });
}

#[test]
fn every_start_is_stored_before_the_network_is_touched() {
    let world = Shared::new();
    let store = TestNv::new(&world);
    let mut profile = profile();
    let mut device = device(&mut profile);
    let mut security = OrderedPlugSecurityStore::commissioned(world.clone());
    // `initialize` never runs: the plug hangs right after construction.
    start(
        &mut device,
        &mut security,
        &mut profile,
        RamChildTableStore::new(),
        &world,
        store.clone(),
        watchdog(),
    )
    .unwrap();
    assert_eq!(store.stored().safety.watchdog_resets, 1);
    assert!(!world.happened("security-load"));
}

#[test]
fn an_unreadable_record_is_a_fault_and_a_missing_one_is_a_first_start() {
    let world = Shared::new();
    let empty = TestNv::new(&world);
    life!(empty, StartupCause::PowerOn, |app, world| {
        assert_eq!(app.fault(), None);
        assert!(!world.relay_on());
    });

    let mut damaged = empty.stored().encode();
    damaged[8] ^= 1;
    for bytes in [&damaged[..], &damaged[..17], &[0u8; 40][..]] {
        let store = TestNv::new(&world);
        store.put(bytes);
        life!(store, StartupCause::PowerOn, |app, world| {
            assert_eq!(app.fault(), Some(Fault::StateUnreadable));
            world.press(100);
            block_on(app.step()).unwrap();
            assert_eq!(app.fault(), None);
        });
        assert_eq!(store.stored().safety.fault, None);
    }
}

#[test]
fn hardware_errors_of_the_store_are_not_hidden() {
    for (read_error, write_error) in [
        (Some(NvError::HardwareError), None),
        (None, Some(NvError::HardwareError)),
    ] {
        let world = Shared::new();
        let mut store = TestNv::new(&world);
        store.read_error = read_error;
        store.write_error = write_error;
        let mut profile = profile();
        let mut device = device(&mut profile);
        let mut security = security_store();
        let result = start(
            &mut device,
            &mut security,
            &mut profile,
            RamChildTableStore::new(),
            &world,
            store,
            StartupCause::PowerOn,
        );
        assert_eq!(
            result.err(),
            Some(PlugRouterError::AppState(NvError::HardwareError))
        );
        assert!(!world.relay_on());
    }
}

#[test]
fn steady_running_writes_energy_once_a_minute() {
    joined_plug!(app, world, _store);
    world.clear_order();
    let mut writes = 0;
    for _ in 0..150 {
        world.run(1_000);
        block_on(app.step()).unwrap();
    }
    writes += world
        .0
        .borrow()
        .order
        .iter()
        .filter(|event| **event == "checkpoint")
        .count();
    assert_eq!(writes, 2);
    assert_eq!(APP_STATE_CHECKPOINT_INTERVAL_MS, 60_000);
}

// --- Resets and the network -------------------------------------------------

#[test]
fn a_finite_step_keeps_one_twenty_ms_receive_slice_and_a_clean_child_table() {
    let world = Shared::new();
    let mut profile = profile();
    let mut device = device(&mut profile);
    let mut security = security_store();
    let children = RecordingChildStore::with_table(world.clone(), child_table(EXTENDED_PAN_ID));
    let mut app = start(
        &mut device,
        &mut security,
        &mut profile,
        children,
        &world,
        TestNv::new(&world),
        StartupCause::PowerOn,
    )
    .unwrap();
    assert!(matches!(
        block_on(app.step()),
        Err(PlugRouterError::NotInitialized)
    ));
    block_on(app.initialize()).unwrap();
    assert!(matches!(
        block_on(app.initialize()),
        Err(PlugRouterError::AlreadyInitialized)
    ));
    assert!(app.router().node().device().is_joined());
    assert_eq!(app.router().children().store().loads, 1);

    let before = app.router().node().device().mac().monotonic_micros();
    assert!(block_on(app.step()).unwrap().network.is_empty());
    let after = app.router().node().device().mac().monotonic_micros();
    assert_eq!(after.wrapping_sub(before), 20_000);
    assert_eq!(app.router().children().store().stores, 0);
}

#[test]
fn a_foreign_child_record_is_cleared_during_initialize() {
    let world = Shared::new();
    let mut profile = profile();
    let mut device = device(&mut profile);
    let mut security = security_store();
    let children = RecordingChildStore::with_table(world.clone(), child_table([0xEE; 8]));
    let mut app = start(
        &mut device,
        &mut security,
        &mut profile,
        children,
        &world,
        TestNv::new(&world),
        StartupCause::PowerOn,
    )
    .unwrap();
    block_on(app.initialize()).unwrap();
    let store = app.router().children().store();
    assert_eq!((store.loads, store.stores), (1, 1));
    assert!(store.table.as_ref().unwrap().is_empty());
    block_on(app.step()).unwrap();
    assert_eq!(app.router().children().store().stores, 1);
}

#[test]
fn a_long_press_stores_relay_off_before_it_resets_the_network() {
    joined_plug!(app, world, store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    assert!(world.relay_on());

    world.press(4_100);
    assert!(!world.relay_on(), "the interrupt opens it at once");
    world.clear_order();
    let outcome = block_on(app.step()).unwrap();
    assert!(outcome.factory_reset);
    assert!(outcome.network.is_empty());
    assert!(world.position("checkpoint") < world.position("security-reset"));
    assert!(world.position("security-reset") < world.position("child-clear"));
    assert!(!store.stored().relay_on);
    assert!(!attribute_on(&app));
    assert!(!app.router().node().device().is_joined());

    // Pairing starts with the next step.
    world.0.borrow_mut().diagnostics.clear();
    block_on(app.step()).unwrap();
    assert_eq!(world.steering_attempts(), 1);
}

#[test]
fn a_factory_reset_keeps_a_latched_trip() {
    joined_plug!(app, world, store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(1_000);
    world.set_reading(Some(OVERLOAD));
    world.run(7_000);
    world.set_reading(Some(GOOD));
    world.press(4_100);
    let outcome = block_on(app.step()).unwrap();
    assert!(outcome.factory_reset);
    assert_eq!(outcome.fault, Some(Fault::OverCurrent));
    assert_eq!(store.stored().safety.fault, Some(Fault::OverCurrent));
}

#[test]
fn a_failed_checkpoint_stops_before_the_network_reset() {
    joined_plug!(app, world, _store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    world.press(4_100);
    app.app_state_mut().write_error = Some(NvError::HardwareError);
    world.clear_order();
    assert!(matches!(
        block_on(app.step()),
        Err(PlugRouterError::AppState(NvError::HardwareError))
    ));
    assert!(!world.relay_on());
    for event in ["security-load", "security-reset", "steering", "child-clear"] {
        assert!(!world.happened(event), "{event}");
    }
}

#[test]
fn a_network_reset_opens_the_relay_and_stores_that_first() {
    joined_plug!(app, world, _store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    world.clear_order();
    app.router_mut()
        .node_mut()
        .device_mut()
        .user_action(UserAction::FactoryReset);
    let outcome = block_on(app.step()).unwrap();
    assert!(matches!(outcome.network.tick, Some(StackEvent::Left)));
    assert!(!world.relay_on());
    let relay_off = world.position("relay-off");
    let checkpoint = world.position("checkpoint");
    assert!(relay_off < checkpoint);
    assert!(checkpoint < world.position("security-reset"));
    assert!(world.position("security-reset") < world.position("child-clear"));
}

#[test]
fn a_basic_reset_opens_the_relay_and_stays_in_the_network() {
    joined_plug!(app, world, _store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    deliver(&mut app, basic_reset_frame());
    world.clear_order();
    let outcome = block_on(app.step()).unwrap();
    assert!(matches!(
        outcome.network.incoming,
        Some(StackEvent::BasicResetToFactoryDefaults)
    ));
    assert!(app.router().node().device().is_joined());
    assert!(!attribute_on(&app));
    assert!(world.position("relay-off") < world.position("checkpoint"));
    assert!(!world.happened("security-reset"));
    assert!(!world.happened("child-clear"));
}

#[test]
fn an_accepted_leave_keeps_the_children_until_the_checkpoint_succeeds() {
    joined_plug!(app, world, _store);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    deliver(&mut app, mgmt_leave_frame(true, false));
    app.app_state_mut().write_error = Some(NvError::HardwareError);
    world.clear_order();
    assert!(block_on(app.step()).is_err());
    // The core makes the Leave itself durable at once, so a power cut cannot
    // bring the old network back. The children wait for the checkpoint.
    assert!(app.router().factory_reset_pending());
    assert!(!world.happened("child-clear"));
    assert!(!world.relay_on());

    app.app_state_mut().write_error = None;
    world.clear_order();
    block_on(app.step()).unwrap();
    assert!(world.position("checkpoint") < world.position("child-clear"));
}

#[test]
fn a_removed_plug_stays_dark_until_a_long_press_starts_pairing() {
    joined_plug!(app, world, _store);
    deliver(&mut app, mgmt_leave_frame(false, false));
    block_on(app.step()).unwrap();
    assert!(app.router().awaiting_commissioning_request());
    world.0.borrow_mut().diagnostics.clear();

    // Well past every join backoff: a removed plug never searches by itself.
    for _ in 0..4 {
        wait_for_join_retry(&mut app);
        block_on(app.step()).unwrap();
    }
    assert_eq!(world.steering_attempts(), 0);
    world.run(3_000);
    assert!(!world.led_blinks());

    // A short press switches the relay and still does not search.
    world.press(100);
    assert!(world.relay_on());
    block_on(app.step()).unwrap();
    assert_eq!(world.steering_attempts(), 0);

    world.press(4_100);
    assert!(world.led_blinks());
    block_on(app.step()).unwrap();
    block_on(app.step()).unwrap();
    assert!(!app.router().awaiting_commissioning_request());
    assert_eq!(world.steering_attempts(), 1);
}

#[test]
fn the_end_device_frontend_shares_the_same_behavior() {
    let world = Shared::new();
    let mut profile = profile();
    let mut device = end_device(&mut profile);
    let mut security = security_store();
    let end_device = AlwaysOnEndDeviceApp::new(
        ZigbeeNode::new(&mut device, &mut security, &mut profile),
        &POLICY,
        RouterParts::new(PlugStatus::new(world.clone()), NoSupervisor, NoDiagnostics),
    )
    .unwrap();
    let mut app = AlwaysOnEndDevicePlugApp::new(
        end_device,
        PlugSettings::default(),
        TestMeter::default(),
        TestNv::new(&world),
        world.clone(),
        StartupCause::PowerOn,
    )
    .unwrap();
    block_on(app.initialize()).unwrap();
    assert!(app.end_device().node().device().is_joined());
    world.run(3_000);
    world.press(100);
    assert!(world.relay_on());
    block_on(app.step()).unwrap();
    assert!(app.end_device().node().profile().component().is_on());
}
