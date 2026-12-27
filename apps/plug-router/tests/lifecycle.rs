#[path = "../../../plug-controller/tests/common/mod.rs"]
mod common;

use core::future::Future;
use core::task::{Context, Poll, Waker};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

use common::{Flash, GOOD, Nor, OVERLOAD, PowerCut};
use embedded_storage::nor_flash::{ErrorType, NorFlash, ReadNorFlash};
use plug_router_app::{
    AlwaysOnEndDevicePlugApp, LocalControl, MeterService, PlugClock, PlugRouterApp,
    PlugRouterError, PlugStatus, SpareSector, network_status_for_router,
};
use router_app::{
    AlwaysOnEndDeviceApp, DiagnosticEvent, Diagnostics, NoDiagnostics, NoSupervisor, NodeArchetype,
    ParentRouterApp, PersistentChildren, RouterParts, RouterPolicy, RouterStatus, Supervisor,
};
use zigbee_aps::PROFILE_HOME_AUTOMATION;
use zigbee_aps::frames::{ApsDeliveryMode, ApsFrameControl, ApsFrameType, ApsHeader};
use zigbee_mac::mock::MockMac;
use zigbee_mac::primitives::{MacFrame, McpsDataIndication};
use zigbee_mac::{MacDriver, PibAttribute, PibValue, PlatformServices};
use zigbee_nwk::DeviceType;
use zigbee_nwk::frames::{NwkFrameControl, NwkFrameType, NwkHeader};
use zigbee_nwk::security::{NwkSecurity, NwkSecurityHeader};
use zigbee_plug_controller::{
    ControlService, MainLoopState, NetworkStatus, Outputs, PlugState, StartUp, StateLog,
    StorageError, Stored, StoredRelay,
};
use zigbee_plug_core::{
    ElectricalSample, Fault, ProtectionConfig, Reading, RetainedMark, StartupCause,
};
use zigbee_plug_profile::ZigbeePlug;
use zigbee_runtime::child_store::{
    ChildStoreError, ChildTableStore, PersistentChild, PersistentChildTable, RamChildTableStore,
};
use zigbee_runtime::event_loop::StackEvent;
use zigbee_runtime::node::ZigbeeNode;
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
    ZigbeePlug::new(SmartPlugReporting::default()).into_device_profile(1)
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

type Order = Rc<RefCell<Vec<&'static str>>>;

/// Flash of the plug state. Its writes show up in the order of events.
#[derive(Clone)]
struct StateFlash {
    flash: Flash,
    order: Order,
}

impl ErrorType for StateFlash {
    type Error = PowerCut;
}

impl ReadNorFlash for StateFlash {
    const READ_SIZE: usize = Flash::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), PowerCut> {
        self.flash.read(offset, bytes)
    }

    fn capacity(&self) -> usize {
        self.flash.capacity()
    }
}

impl NorFlash for StateFlash {
    const WRITE_SIZE: usize = Flash::WRITE_SIZE;
    const ERASE_SIZE: usize = Flash::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), PowerCut> {
        self.flash.erase(from, to)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), PowerCut> {
        self.flash.write(offset, bytes)?;
        // A whole record; anything shorter only withdraws.
        self.order.borrow_mut().push(if bytes.len() > 4 {
            "stored"
        } else {
            "withdrawn"
        });
        Ok(())
    }
}

/// The control interrupt, its hardware, and the clock.
struct World {
    control: ControlService<StateFlash>,
    now_ms: u32,
    reading: Option<Reading>,
    pressed: bool,
    /// Uses of the control service so far, and those that find the meter
    /// answering.
    uses: u32,
    meter_answers: Range<u32>,
    outputs: Outputs,
    diagnostics: Vec<DiagnosticEvent>,
    /// Someone presses the button all the time.
    keeps_pressing: bool,
}

#[derive(Clone)]
struct Shared {
    world: Rc<RefCell<World>>,
    flash: Flash,
    order: Order,
}

impl Shared {
    fn new() -> Self {
        Self::start(Nor::new(), StartupCause::PowerOn)
    }

    fn start(nor: Nor, cause: StartupCause) -> Self {
        let flash = Flash::new(nor);
        let order = Order::default();
        let state = StateFlash {
            flash: flash.clone(),
            order: order.clone(),
        };
        let control = ControlService::start(ProtectionConfig::DEFAULT, state, cause, 0).unwrap();
        let world = World {
            control,
            now_ms: 0,
            reading: Some(GOOD),
            pressed: false,
            uses: 0,
            meter_answers: 0..0,
            outputs: Outputs {
                relay_on: false,
                led_on: false,
                feed_watchdog: true,
                clean: false,
            },
            diagnostics: Vec::new(),
            keeps_pressing: false,
        };
        Self {
            world: Rc::new(RefCell::new(world)),
            flash,
            order,
        }
    }

    /// The next life, after a power cut now.
    fn power_cycle(&self) -> Self {
        Self::start(self.flash.content(), StartupCause::PowerOn)
    }

    /// The next life, after a watchdog reset now.
    fn watchdog_reset(&self) -> Self {
        let mark = RetainedMark::of(self.world.borrow().outputs.clean);
        Self::start(
            self.flash.content(),
            RetainedMark::startup_cause(true, mark),
        )
    }

    /// What a restart would find.
    fn stored(&self) -> PlugState {
        *StateLog::open(Flash::new(self.flash.content()))
            .unwrap()
            .state()
    }

    /// Let the interrupt run while the main loop does not.
    fn run(&self, duration_ms: u32) {
        let world = &mut *self.world.borrow_mut();
        for _ in 0..duration_ms / 10 {
            world.now_ms += 10;
            if world.now_ms.is_multiple_of(1_000)
                && let Some(reading) = world.reading
            {
                world.control.guard_mut().on_reading(world.now_ms, reading);
            }
            world.outputs = world.control.tick(world.now_ms, world.pressed);
            world.control.secure(world.now_ms);
        }
    }

    fn press(&self, duration_ms: u32) {
        self.world.borrow_mut().pressed = true;
        self.run(duration_ms);
        self.world.borrow_mut().pressed = false;
        self.run(100);
    }

    fn set_reading(&self, reading: Option<Reading>) {
        self.world.borrow_mut().reading = reading;
    }

    fn relay_on(&self) -> bool {
        self.world.borrow().outputs.relay_on
    }

    fn fault(&self) -> Option<Fault> {
        self.world.borrow().control.guard().fault()
    }

    fn led_blinks(&self) -> bool {
        let first = self.world.borrow().outputs.led_on;
        (0..100).any(|_| {
            self.run(10);
            self.world.borrow().outputs.led_on != first
        })
    }

    fn clear_order(&self) {
        self.order.borrow_mut().clear();
    }

    fn log(&self, event: &'static str) {
        self.order.borrow_mut().push(event);
    }

    /// Position of the first `event`; panics if it never happened.
    fn position(&self, event: &str) -> usize {
        let order = self.order.borrow();
        order
            .iter()
            .position(|entry| *entry == event)
            .unwrap_or_else(|| panic!("no {event} in {order:?}"))
    }

    fn happened(&self, event: &str) -> bool {
        self.order.borrow().contains(&event)
    }

    fn steering_attempts(&self) -> usize {
        self.world
            .borrow()
            .diagnostics
            .iter()
            .filter(|event| matches!(event, DiagnosticEvent::CommissioningAttempt { .. }))
            .count()
    }
}

impl LocalControl for Shared {
    type Flash = StateFlash;

    fn with_control<R>(&mut self, f: impl FnOnce(&mut ControlService<StateFlash>, u32) -> R) -> R {
        let world = &mut *self.world.borrow_mut();
        world
            .control
            .note_meter(world.meter_answers.contains(&world.uses));
        world.uses += 1;
        let result = f(&mut world.control, world.now_ms);
        if world.outputs.relay_on && !world.control.guard().relay_on() {
            world.outputs.relay_on = false;
            self.log("relay-off");
        }
        world.control.secure(world.now_ms);
        result
    }
}

impl PlugClock for Shared {
    fn now_ms(&mut self) -> u32 {
        self.world.borrow().now_ms
    }
}

/// The router waits in slices of its receive window.
const PAUSE_SLICE_MS: u32 = 20;

/// The interrupt goes on while the router waits before it resets.
impl Supervisor for Shared {
    fn heartbeat(&mut self) {
        if !self.happened("receiver-off") {
            return;
        }
        self.log("pause");
        {
            let world = &mut *self.world.borrow_mut();
            // A short press every second.
            world.pressed = world.keeps_pressing && world.now_ms % 1_000 < 300;
        }
        self.run(PAUSE_SLICE_MS);
    }

    fn max_wait_ms(&self) -> Option<u32> {
        None
    }

    fn reset(&mut self) -> ! {
        self.log("reset");
        panic!("reset")
    }
}

/// Captures the shared router's own lifecycle diagnostics so tests observe
/// commissioning decisions instead of inferring them from store traffic.
impl Diagnostics for Shared {
    fn record(&mut self, event: DiagnosticEvent) {
        if matches!(event, DiagnosticEvent::Fatal(_)) {
            // The router's own end begins: its receiver goes off next.
            self.log("receiver-off");
        }
        self.world.borrow_mut().diagnostics.push(event);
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
        let sample = self.samples.pop_front()?;
        self.total_energy_uwh = self.total_energy_uwh.max(sample.total_energy_uwh);
        Some(sample)
    }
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

impl SpareSector for RecordingChildStore {
    fn prepare(&mut self) {
        self.order.log("prepare-children");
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

impl SpareSector for OrderedPlugSecurityStore {
    fn prepare(&mut self) {
        self.order.log("prepare-security");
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

/// Write Attributes for one enum8 attribute of the OnOff cluster.
fn write_on_off_attribute(attribute: u16, value: u8) -> MacFrame {
    let [low, high] = attribute.to_le_bytes();
    unicast(
        zigbee_zcl::ClusterId::ON_OFF.0,
        &[0x10, 0x43, 0x02, low, high, 0x30, value],
    )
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
    unicast(zigbee_zcl::ClusterId::BASIC.0, &zcl_bytes[..zcl_len])
}

/// A secured frame from the coordinator to endpoint 1.
fn unicast(cluster: u16, zcl: &[u8]) -> MacFrame {
    let aps_header = ApsHeader {
        frame_control: ApsFrameControl {
            frame_type: ApsFrameType::Data as u8,
            delivery_mode: ApsDeliveryMode::Unicast as u8,
            ack_request: true,
            ..Default::default()
        },
        dst_endpoint: Some(1),
        cluster_id: Some(cluster),
        profile_id: Some(PROFILE_HOME_AUTOMATION),
        src_endpoint: Some(1),
        aps_counter: 2,
        ..Default::default()
    };
    let mut aps = [0u8; 64];
    let aps_header_len = aps_header.serialize(&mut aps);
    let aps_len = aps_header_len + zcl.len();
    aps[aps_header_len..aps_len].copy_from_slice(zcl);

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
    PlugRouterApp<'a, MockMac, S, C, Shared, Shared, Shared, TestMeter, Shared>;

fn start<'a, S, C>(
    device: &'a mut ZigbeeDevice<MockMac, Router>,
    security: &'a mut S,
    profile: &'a mut TestProfile,
    children: C,
    world: &Shared,
) -> TestApp<'a, S, C>
where
    S: SecurityStateStore + SpareSector,
    C: ChildTableStore + SpareSector,
{
    let parent = ParentRouterApp::new(
        ZigbeeNode::new(device, security, profile),
        PersistentChildren::new(children),
        &POLICY,
        RouterParts::new(PlugStatus::new(world.clone()), world.clone(), world.clone()),
    )
    .unwrap();
    PlugRouterApp::new(parent, TestMeter::default(), world.clone())
}

/// `let mut app` of a joined plug that has run for a few seconds.
macro_rules! joined_plug {
    ($app:ident, $world:ident) => {
        joined_plug!($app, $world, Shared::new());
    };
    ($app:ident, $world:ident, $start:expr) => {
        let $world = $start;
        let mut profile = profile();
        let mut device = device(&mut profile);
        let mut security = OrderedPlugSecurityStore::commissioned($world.clone());
        let children =
            RecordingChildStore::with_table($world.clone(), child_table(EXTENDED_PAN_ID));
        let mut $app = start(&mut device, &mut security, &mut profile, children, &$world);
        block_on($app.initialize()).unwrap();
        $world.run(3_010);
        block_on($app.step()).unwrap();
    };
}

fn attribute_on<S: SecurityStateStore + SpareSector, C: ChildTableStore + SpareSector>(
    app: &TestApp<'_, S, C>,
) -> bool {
    app.router().node().profile().component().is_on()
}

/// Run both loops until every ordinary change is stored.
fn settle<S: SecurityStateStore + SpareSector, C: ChildTableStore + SpareSector>(
    app: &mut TestApp<'_, S, C>,
    world: &Shared,
) {
    for _ in 0..22 {
        world.run(1_000);
        block_on(app.step()).unwrap();
    }
}

/// A command from the network, as the ZCL dispatcher leaves it.
fn command<S: SecurityStateStore + SpareSector, C: ChildTableStore + SpareSector>(
    app: &mut TestApp<'_, S, C>,
    on: bool,
) {
    app.router_mut()
        .node_mut()
        .profile_mut()
        .component_mut()
        .local_set_on(on);
}

fn deliver<S: SecurityStateStore + SpareSector, C: ChildTableStore + SpareSector>(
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

/// Deliver one frame and handle it.
fn receive<S: SecurityStateStore + SpareSector, C: ChildTableStore + SpareSector>(
    app: &mut TestApp<'_, S, C>,
    frame: MacFrame,
) {
    deliver(app, frame);
    block_on(app.step()).unwrap();
    let mac = app.router_mut().node_mut().device_mut().mac_mut();
    mac.set_rx_delay_us(u32::MAX);
}

fn wait_for_join_retry<S: SecurityStateStore + SpareSector, C: ChildTableStore + SpareSector>(
    app: &mut TestApp<'_, S, C>,
) {
    let mac = app.router_mut().node_mut().device_mut().mac_mut();
    block_on(mac.delay_micros(POLICY.join_retry_max_ms * 1_000));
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
    joined_plug!(app, world);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    assert!(world.relay_on());
    settle(&mut app, &world);
    assert_eq!(world.stored().relay, StoredRelay::Closed);

    world.press(100);
    assert!(!world.relay_on());
    assert_eq!(world.stored().relay, StoredRelay::Unsettled, "at once");
    settle(&mut app, &world);
    assert!(!attribute_on(&app));
    assert_eq!(world.stored().relay, StoredRelay::Open);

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
    );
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
    joined_plug!(app, world);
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
    joined_plug!(app, world);
    app.router_mut()
        .node_mut()
        .profile_mut()
        .component_mut()
        .on_off_mut()
        .handle_command(CMD_ON_WITH_TIMED_OFF, &[0x00, 0x03, 0x00, 0x05, 0x00])
        .unwrap();
    block_on(app.step()).unwrap();
    world.run(10);
    assert!(world.relay_on());

    // The main loop is late, the relay is not.
    world.run(280);
    assert!(world.relay_on());
    world.run(120);
    assert!(!world.relay_on());
    block_on(app.step()).unwrap();
    assert!(!attribute_on(&app));
    block_on(app.step()).unwrap();
    assert!(!world.relay_on() && !attribute_on(&app));
}

#[test]
fn samples_reach_the_clusters() {
    joined_plug!(app, _world);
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
    assert_eq!(plug.total_energy_delivered_wh(), 5);
    assert_eq!(block_on(app.step()).unwrap().sample, None);
}

// --- Trips and restarts -----------------------------------------------------

#[test]
fn a_trip_is_stored_before_the_network_step_and_vetoes_every_on() {
    joined_plug!(app, world);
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
    assert!(world.position("stored") < world.position("security-reset"));
    assert_eq!(world.stored().fault, Some(Fault::OverCurrent));
    assert_eq!(world.stored().relay, StoredRelay::Open);
    assert!(!attribute_on(&app));

    world.set_reading(Some(GOOD));
    world.run(5_000);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10_000);
    assert!(!world.relay_on());
    assert!(!attribute_on(&app));
}

/// The meter reports while the network step runs in which an Off arrives. The
/// record of the open relay already holds that energy.
#[test]
fn the_record_at_the_opening_holds_the_newest_energy() {
    joined_plug!(app, world);
    command(&mut app, true);
    settle(&mut app, &world);
    assert!(world.relay_on());
    for total_energy_uwh in [1_000, 2_000] {
        app.meter_mut().samples.push_back(ElectricalSample {
            voltage_mv: 230_000,
            current_ma: 1_000,
            active_power_mw: 230_000,
            frequency_millihz: Some(50_000),
            total_energy_uwh,
        });
    }
    receive(
        &mut app,
        unicast(zigbee_zcl::ClusterId::ON_OFF.0, &[0x01, 0x44, 0x00]),
    );
    assert!(!world.relay_on());
    let stored = world.stored();
    assert_eq!(
        (stored.relay, stored.energy_uwh),
        (StoredRelay::Open, 2_000)
    );
}

/// The setting a hub writes with a plain Write Attributes command.
#[test]
fn a_written_start_up_setting_survives_a_power_cut_and_decides() {
    for (value, setting, closes) in [
        (0x00, StartUp::Off, false),
        (0x01, StartUp::On, true),
        (0x02, StartUp::Toggle, true),
        (0xFF, StartUp::Previous, false),
    ] {
        // The relay is off all the time.
        let first = {
            joined_plug!(app, world);
            receive(&mut app, write_on_off_attribute(0x4003, value));
            settle(&mut app, &world);
            assert!(!world.relay_on());
            assert_eq!(world.stored().start_up, setting);
            world
        };
        joined_plug!(app, world, first.power_cycle());
        let plug = app.router().node().profile().component();
        assert_eq!(plug.start_up(), value, "reads back");
        assert_eq!(world.relay_on(), closes, "{setting:?}");
        assert_eq!(attribute_on(&app), closes);
    }

    // A value the attribute does not have changes nothing.
    joined_plug!(app, world);
    receive(&mut app, write_on_off_attribute(0x4003, 0x05));
    settle(&mut app, &world);
    assert_eq!(world.stored().start_up, StartUp::Previous);
}

/// A main loop that hangs in its next network step has stored "off" already,
/// even right after another record.
#[test]
fn a_start_up_off_is_stored_before_the_next_network_step() {
    joined_plug!(app, world);
    command(&mut app, true);
    settle(&mut app, &world);
    assert_eq!(world.stored().relay, StoredRelay::Closed);
    let mut local = world.clone();
    local.with_control(|control, now_ms| {
        let state = MainLoopState {
            start_up: StartUp::Previous,
            energy_uwh: 0,
            energy_is_measured: true,
        };
        assert_eq!(control.store(now_ms, state, true), Ok(Stored::Done));
    });
    receive(&mut app, write_on_off_attribute(0x4003, 0x00));
    assert_eq!(world.stored().start_up, StartUp::Off);
    assert!(world.relay_on(), "nothing changes now");
    for next in [world.power_cycle(), world.watchdog_reset()] {
        next.run(5_000);
        assert!(!next.relay_on());
    }
}

/// Every pass has erased sectors ready for the plug state and both journals.
#[test]
fn every_pass_prepares_the_next_sectors() {
    joined_plug!(app, world);
    settle(&mut app, &world);
    // Fill the sector in use; the next record takes the prepared one.
    let erases = world.flash.content().erases;
    let mut local = world.clone();
    for energy_uwh in 1..=128 {
        let state = MainLoopState {
            start_up: StartUp::Previous,
            energy_uwh,
            energy_is_measured: true,
        };
        let stored = local.with_control(|control, now_ms| control.store(now_ms, state, true));
        assert_eq!(stored, Ok(Stored::Done));
    }
    assert_eq!(world.flash.content().erases, erases, "no erase in a store");
    world.order.borrow_mut().clear();
    block_on(app.step()).unwrap();
    assert_eq!(world.flash.content().erases, erases + 1);
    assert!(world.happened("prepare-security") && world.happened("prepare-children"));
}

/// A factory reset stores its record first, also if both sectors are full and the
/// meter begins to answer at any moment of that pass.
#[test]
fn a_factory_reset_waits_for_its_record() {
    for skip in 0..16 {
        joined_plug!(app, world);
        settle(&mut app, &world);
        let mut local = world.clone();
        let mut energy_uwh = 1;
        while local.with_control(|control, now_ms| {
            let state = MainLoopState {
                start_up: StartUp::On,
                energy_uwh,
                energy_is_measured: true,
            };
            control.store(now_ms, state, true)
        }) == Ok(Stored::Done)
        {
            energy_uwh += 1;
        }
        app.meter_mut().total_energy_uwh = 4_321;
        world.press(4_100);
        let first = world.world.borrow().uses + skip;
        world.world.borrow_mut().meter_answers = first..first + 9;
        world.order.borrow_mut().clear();
        assert!(block_on(app.step()).unwrap().factory_reset);
        assert!(world.position("stored") < world.position("security-reset"));
        let stored = world.stored();
        assert_eq!(stored.start_up, StartUp::Previous, "{skip}");
        assert_eq!(stored.energy_uwh, 4_321);
    }
}

#[test]
fn both_resets_return_the_setting_to_previous() {
    for factory_reset in [false, true] {
        joined_plug!(app, world);
        receive(&mut app, write_on_off_attribute(0x4003, 0x01));
        settle(&mut app, &world);
        assert_eq!(world.stored().start_up, StartUp::On);
        if factory_reset {
            world.press(4_100);
            assert!(block_on(app.step()).unwrap().factory_reset);
        } else {
            let plug = app.router_mut().node_mut().profile_mut().component_mut();
            plug.on_off_mut().reset_to_factory_defaults();
            settle(&mut app, &world);
        }
        assert_eq!(world.stored().start_up, StartUp::Previous);
        let plug = app.router().node().profile().component();
        assert_eq!(plug.start_up(), 0xFF);
    }
}

#[test]
fn relay_attribute_and_energy_come_back_together() {
    let first = {
        joined_plug!(app, world);
        command(&mut app, true);
        app.meter_mut().total_energy_uwh = 123_456;
        settle(&mut app, &world);
        assert!(world.relay_on());
        world
    };
    for next in [first.power_cycle(), first.watchdog_reset()] {
        joined_plug!(app, world, next);
        assert!(world.relay_on());
        assert!(attribute_on(&app));
        assert_eq!(app.meter().total_energy_uwh, 123_456);
    }
}

// --- Resets and the network -------------------------------------------------

#[test]
fn a_finite_step_keeps_one_twenty_ms_receive_slice_and_a_clean_child_table() {
    let world = Shared::new();
    let mut profile = profile();
    let mut device = device(&mut profile);
    let mut security = security_store();
    let children = RecordingChildStore::with_table(world.clone(), child_table(EXTENDED_PAN_ID));
    let mut app = start(&mut device, &mut security, &mut profile, children, &world);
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
    let mut app = start(&mut device, &mut security, &mut profile, children, &world);
    block_on(app.initialize()).unwrap();
    let store = app.router().children().store();
    assert_eq!((store.loads, store.stores), (1, 1));
    assert!(store.table.as_ref().unwrap().is_empty());
    block_on(app.step()).unwrap();
    assert_eq!(app.router().children().store().stores, 1);
}

#[test]
fn a_long_press_stores_relay_off_before_it_resets_the_network() {
    joined_plug!(app, world);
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
    assert!(world.position("stored") < world.position("security-reset"));
    assert!(world.position("security-reset") < world.position("child-clear"));
    assert_eq!(world.stored().relay, StoredRelay::Open);
    assert!(!attribute_on(&app));
    assert!(!app.router().node().device().is_joined());

    // Pairing starts with the next step.
    world.world.borrow_mut().diagnostics.clear();
    block_on(app.step()).unwrap();
    assert_eq!(world.steering_attempts(), 1);
}

#[test]
fn a_factory_reset_keeps_a_latched_trip() {
    joined_plug!(app, world);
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
    assert_eq!(world.stored().fault, Some(Fault::OverCurrent));
}

#[test]
fn a_failed_store_stops_before_the_network_reset() {
    joined_plug!(app, world);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    world.press(4_100);
    world.flash.cut_after(0);
    world.clear_order();
    assert!(matches!(
        block_on(app.step()),
        Err(PlugRouterError::Storage(StorageError))
    ));
    assert!(!world.relay_on());
    for event in ["security-load", "security-reset", "steering", "child-clear"] {
        assert!(!world.happened(event), "{event}");
    }
}

#[test]
fn a_network_reset_opens_the_relay_and_stores_that_first() {
    joined_plug!(app, world);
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
    let stored = world.position("stored");
    assert!(relay_off < stored);
    assert!(stored < world.position("security-reset"));
    assert!(world.position("security-reset") < world.position("child-clear"));
}

#[test]
fn a_basic_reset_opens_the_relay_and_stays_in_the_network() {
    joined_plug!(app, world);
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
    assert!(world.position("relay-off") < world.position("withdrawn"));
    assert!(!world.happened("security-reset"));
    assert!(!world.happened("child-clear"));
}

#[test]
fn an_accepted_leave_keeps_the_children_until_the_plug_state_is_stored() {
    joined_plug!(app, world);
    command(&mut app, true);
    block_on(app.step()).unwrap();
    world.run(10);
    deliver(&mut app, mgmt_leave_frame(true, false));
    world.flash.cut_after(0);
    world.clear_order();
    assert!(block_on(app.step()).is_err());
    // The core makes the Leave itself durable at once, so a power cut cannot
    // bring the old network back. The children wait for the plug state.
    assert!(app.router().factory_reset_pending());
    assert!(!world.happened("child-clear"));
    assert!(!world.relay_on());

    world.flash.cut_after(usize::MAX);
    world.clear_order();
    block_on(app.step()).unwrap();
    assert!(world.position("stored") < world.position("child-clear"));
}

#[test]
fn a_removed_plug_stays_dark_until_a_long_press_starts_pairing() {
    joined_plug!(app, world);
    deliver(&mut app, mgmt_leave_frame(false, false));
    block_on(app.step()).unwrap();
    assert!(app.router().awaiting_commissioning_request());
    world.world.borrow_mut().diagnostics.clear();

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
    let mut app = AlwaysOnEndDevicePlugApp::new(end_device, TestMeter::default(), world.clone());
    block_on(app.initialize()).unwrap();
    assert!(app.end_device().node().device().is_joined());
    world.run(3_000);
    world.press(100);
    assert!(world.relay_on());
    block_on(app.step()).unwrap();
    assert!(app.end_device().node().profile().component().is_on());
}

/// End `app` after an error. Returns when it resets.
fn end<S: SecurityStateStore + SpareSector, C: ChildTableStore + SpareSector>(
    app: &mut TestApp<'_, S, C>,
    error: PlugRouterError,
) {
    let reset = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        block_on(app.fatal(error));
    }));
    assert_eq!(reset.unwrap_err().downcast_ref::<&str>(), Some(&"reset"));
}

/// The network application does not run in the router's pause, and the pause
/// must not begin with a closed relay or with a permit to close it.
#[test]
fn after_an_error_the_relay_opens_before_the_pause_and_the_reset() {
    joined_plug!(app, world);
    command(&mut app, true);
    settle(&mut app, &world);
    assert!(world.relay_on());
    assert!(world.stored().restores());
    world.clear_order();
    world.world.borrow_mut().keeps_pressing = true;
    let before = app.router().node().device().mac().monotonic_micros();

    end(
        &mut app,
        PlugRouterError::Router(router_app::RouterAppError::NotInitialized),
    );

    let relay_off = world.position("relay-off");
    let withdrawn = world.position("withdrawn");
    let receiver_off = world.position("receiver-off");
    assert!(relay_off < receiver_off && withdrawn < receiver_off);
    let order = world.order.borrow();
    let slices = order.iter().filter(|event| **event == "pause").count();
    assert_eq!(slices as u32 * PAUSE_SLICE_MS, 30_000);
    assert_eq!(order.iter().filter(|event| **event == "reset").count(), 1);
    assert_eq!(order.last(), Some(&"reset"));
    drop(order);
    let mac = app.router().node().device().mac();
    assert_eq!(
        mac.monotonic_micros().wrapping_sub(before),
        router_app::FAULT_RESET_PAUSE_US
    );
    assert_eq!(
        block_on(mac.mlme_get(PibAttribute::MacRxOnWhenIdle)),
        Ok(PibValue::Bool(false))
    );
    // Thirty presses and a good meter have not closed it, and the interrupt
    // still feeds the watchdog.
    assert!(!world.relay_on());
    assert!(world.world.borrow().outputs.feed_watchdog);
    // Nor does anything after the restart.
    assert!(!world.stored().restores());
    let next = world.watchdog_reset();
    next.run(5_000);
    assert!(!next.relay_on());
}

/// Only the plug itself must not close the relay after an error. The user can.
#[test]
fn after_the_restart_the_button_and_a_command_close_the_relay_as_usual() {
    joined_plug!(app, world);
    command(&mut app, true);
    settle(&mut app, &world);
    assert!(world.relay_on());
    end(&mut app, PlugRouterError::Storage(StorageError));

    // The button, before any network.
    let next = world.watchdog_reset();
    next.run(5_000);
    assert_eq!((next.relay_on(), next.fault()), (false, None));
    next.press(100);
    next.run(5_000);
    assert!(next.relay_on());

    // A command from the network.
    {
        joined_plug!(app, next, world.watchdog_reset());
        assert!(!next.relay_on() && !attribute_on(&app));
        command(&mut app, true);
        settle(&mut app, &next);
        assert!(next.relay_on() && attribute_on(&app));
    }

    // The third restart in a row latches a fault. As after a trip, one press
    // clears it and the next one closes the relay.
    let third = world.watchdog_reset().watchdog_reset().watchdog_reset();
    third.run(5_000);
    assert_eq!(third.fault(), Some(Fault::RepeatedResets));
    third.press(100);
    third.run(5_000);
    assert_eq!((third.relay_on(), third.fault()), (false, None));
    third.press(100);
    third.run(5_000);
    assert!(third.relay_on());
}

/// The permit cannot be withdrawn: the relay is open all the same, the router
/// does not get to its reset, and the interrupt lets the watchdog end it.
#[test]
fn a_flash_that_refuses_the_withdrawal_ends_in_the_watchdog() {
    joined_plug!(app, world);
    command(&mut app, true);
    settle(&mut app, &world);
    assert!(world.relay_on());
    world.flash.cut_after(0);
    world.clear_order();
    let mut context = Context::from_waker(Waker::noop());
    {
        let mut fatal = std::pin::pin!(app.fatal(PlugRouterError::Storage(StorageError)));
        assert!(fatal.as_mut().poll(&mut context).is_pending());
        assert!(!world.relay_on());
        for _ in 0..200 {
            world.run(1_000);
            assert!(fatal.as_mut().poll(&mut context).is_pending());
        }
    }
    assert!(!world.relay_on());
    assert!(!world.world.borrow().outputs.feed_watchdog);
    assert!(!world.happened("receiver-off") && !world.happened("reset"));
}
