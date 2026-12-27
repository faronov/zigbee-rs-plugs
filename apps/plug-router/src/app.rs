//! Smart-plug state machine layered on a statically selected router frontend.

use core::future::{Future, poll_fn};
use core::task::Poll;

use router_app::{AlwaysOnEndDeviceApp, Diagnostics, RouterAppError, StepEvents, Supervisor};
#[cfg(feature = "router")]
use router_app::{ApsTableLifecycle, NoApsTables, NoObserver, ParentRouterApp};
use zigbee_mac::MacDriver;
#[cfg(feature = "router")]
use zigbee_mac::ParentMacDriver;
use zigbee_plug_controller::{MainLoopState, NetworkStatus, StartUp, StorageError, Stored};
use zigbee_plug_core::{ElectricalSample, Fault};
use zigbee_plug_profile::ZigbeePlug;
#[cfg(feature = "router")]
use zigbee_runtime::child_store::ChildTableStore;
use zigbee_runtime::profile::DeviceProfile;
#[cfg(feature = "router")]
use zigbee_runtime::role::Router;
use zigbee_runtime::security_store::{SecurityStateStore, SecurityStoreError};

use crate::capabilities::{LocalControl, PlugClock};
use crate::journal::SpareSector;
use crate::meter::MeterService;
use crate::status::PlugStatus;

const ON_OFF_TICK_MS: u32 = 100;

type PlugProfile = DeviceProfile<ZigbeePlug>;
#[cfg(feature = "router")]
type PlugParent<'a, M, S, C, L, Sv, D, A> =
    ParentRouterApp<'a, M, S, PlugProfile, C, PlugStatus<L>, Sv, D, NoObserver, A>;
type PlugEndDevice<'a, M, S, L, Sv, D> =
    AlwaysOnEndDeviceApp<'a, M, S, PlugProfile, PlugStatus<L>, Sv, D>;
#[cfg(feature = "router")]
type ParentPlugCore<'a, M, S, C, L, Sv, D, Me, Cl, A> =
    PlugCore<PlugParent<'a, M, S, C, L, Sv, D, A>, Me, Cl>;
type EndDevicePlugCore<'a, M, S, L, Sv, D, Me, Cl> =
    PlugCore<PlugEndDevice<'a, M, S, L, Sv, D>, Me, Cl>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlugRouterError {
    AlreadyInitialized,
    NotInitialized,
    Router(RouterAppError),
    Storage(StorageError),
}

impl From<RouterAppError> for PlugRouterError {
    fn from(error: RouterAppError) -> Self {
        Self::Router(error)
    }
}

/// For the router's status and diagnostics only.
impl From<PlugRouterError> for RouterAppError {
    fn from(error: PlugRouterError) -> Self {
        match error {
            PlugRouterError::AlreadyInitialized => Self::AlreadyInitialized,
            PlugRouterError::NotInitialized => Self::NotInitialized,
            PlugRouterError::Router(error) => error,
            PlugRouterError::Storage(StorageError) => Self::Security(SecurityStoreError::Hardware),
        }
    }
}

impl From<StorageError> for PlugRouterError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

#[derive(Debug)]
pub struct PlugStepOutcome {
    pub network: StepEvents,
    pub sample: Option<ElectricalSample>,
    pub fault: Option<Fault>,
    pub factory_reset: bool,
}

/// The exact network surface needed by the private plug behavior core.
///
/// This is deliberately private and narrow. It is not a platform abstraction:
/// the only implementations are the two statically typed `router-app`
/// frontends used by this crate.
trait PlugNetworkFrontend {
    type Local: LocalControl;

    fn plug_mut(&mut self) -> &mut ZigbeePlug;
    fn local_mut(&mut self) -> &mut Self::Local;
    fn factory_reset_pending(&self) -> bool;
    /// Factory-new after a Leave: no network search before a long press.
    fn awaiting_commissioning_request(&self) -> bool;
    fn initialize_frontend(&mut self) -> impl Future<Output = Result<(), RouterAppError>> + '_;
    fn step_frontend(&mut self) -> impl Future<Output = Result<StepEvents, RouterAppError>> + '_;
    async fn urgent_factory_reset_frontend(&mut self) -> Result<(), RouterAppError>;
    /// Receiver off, a pause, and [`Supervisor::reset`].
    async fn fatal_frontend(&mut self, error: RouterAppError) -> !;
    /// See [`SpareSector::prepare`].
    fn prepare_journals(&mut self);
}

#[cfg(feature = "router")]
impl<'a, M, S, C, L, Sv, D, A> PlugNetworkFrontend for PlugParent<'a, M, S, C, L, Sv, D, A>
where
    M: ParentMacDriver,
    S: SecurityStateStore + SpareSector,
    C: ChildTableStore + SpareSector,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    A: ApsTableLifecycle<M, S, PlugProfile, Router>,
{
    type Local = L;

    fn plug_mut(&mut self) -> &mut ZigbeePlug {
        self.node_mut().profile_mut().component_mut()
    }

    fn local_mut(&mut self) -> &mut Self::Local {
        self.parts_mut().status.local_mut()
    }

    fn factory_reset_pending(&self) -> bool {
        ParentRouterApp::factory_reset_pending(self)
    }

    fn awaiting_commissioning_request(&self) -> bool {
        ParentRouterApp::awaiting_commissioning_request(self)
    }

    fn initialize_frontend(&mut self) -> impl Future<Output = Result<(), RouterAppError>> + '_ {
        self.initialize_deferred_factory_reset()
    }

    fn step_frontend(&mut self) -> impl Future<Output = Result<StepEvents, RouterAppError>> + '_ {
        self.step_deferred_factory_reset()
    }

    async fn urgent_factory_reset_frontend(&mut self) -> Result<(), RouterAppError> {
        if self.factory_reset_pending() {
            self.complete_pending_factory_reset_and_recommission().await
        } else {
            self.urgent_factory_reset_and_recommission().await
        }
    }

    async fn fatal_frontend(&mut self, error: RouterAppError) -> ! {
        self.fatal(error).await
    }

    fn prepare_journals(&mut self) {
        self.node_mut().device_and_security_store_mut().1.prepare();
        self.children_mut().store_mut().prepare();
    }
}

impl<'a, M, S, L, Sv, D> PlugNetworkFrontend for PlugEndDevice<'a, M, S, L, Sv, D>
where
    M: MacDriver,
    S: SecurityStateStore + SpareSector,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
{
    type Local = L;

    fn plug_mut(&mut self) -> &mut ZigbeePlug {
        self.node_mut().profile_mut().component_mut()
    }

    fn local_mut(&mut self) -> &mut Self::Local {
        self.parts_mut().status.local_mut()
    }

    fn factory_reset_pending(&self) -> bool {
        AlwaysOnEndDeviceApp::factory_reset_pending(self)
    }

    fn awaiting_commissioning_request(&self) -> bool {
        AlwaysOnEndDeviceApp::awaiting_commissioning_request(self)
    }

    fn initialize_frontend(&mut self) -> impl Future<Output = Result<(), RouterAppError>> + '_ {
        self.initialize_deferred_factory_reset()
    }

    fn step_frontend(&mut self) -> impl Future<Output = Result<StepEvents, RouterAppError>> + '_ {
        self.step_deferred_factory_reset()
    }

    async fn urgent_factory_reset_frontend(&mut self) -> Result<(), RouterAppError> {
        if self.factory_reset_pending() {
            self.complete_pending_factory_reset_and_recommission().await
        } else {
            self.urgent_factory_reset_and_recommission().await
        }
    }

    async fn fatal_frontend(&mut self, error: RouterAppError) -> ! {
        self.fatal(error).await
    }

    fn prepare_journals(&mut self) {
        self.node_mut().device_and_security_store_mut().1.prepare();
    }
}

/// The single implementation of plug behavior shared by parent-router and
/// always-on End Device frontends.
struct PlugCore<R, Me, Cl>
where
    R: PlugNetworkFrontend,
    Me: MeterService,
    Cl: PlugClock,
{
    router: R,
    meter: Me,
    clock: Cl,
    hundred_ms_anchor: u32,
    /// OnOff as last exchanged with the control service.
    attribute_on: bool,
    initialized: bool,
}

impl<R, Me, Cl> PlugCore<R, Me, Cl>
where
    R: PlugNetworkFrontend,
    Me: MeterService,
    Cl: PlugClock,
{
    /// The control interrupt runs already and has decided how to start. This
    /// brings the clusters and the energy total in line with it.
    fn new(mut router: R, mut meter: Me, mut clock: Cl) -> Self {
        let (attribute_on, stored) = router
            .local_mut()
            .with_control(|control, _| (control.guard().wants_on(), *control.stored()));
        meter.restore_energy_uwh(stored.energy_uwh);
        let plug = router.plug_mut();
        plug.set_start_up(stored.start_up as u8);
        plug.local_set_on(attribute_on);
        Self {
            hundred_ms_anchor: clock.now_ms(),
            router,
            meter,
            clock,
            attribute_on,
            initialized: false,
        }
    }

    fn meter(&self) -> &Me {
        &self.meter
    }

    fn meter_mut(&mut self) -> &mut Me {
        &mut self.meter
    }

    fn clock_mut(&mut self) -> &mut Cl {
        &mut self.clock
    }

    fn fault(&mut self) -> Option<Fault> {
        self.router
            .local_mut()
            .with_control(|control, _| control.guard().fault())
    }

    /// Bring the OnOff attribute and the relay in step, both ways.
    fn exchange_relay(&mut self) {
        let plug = self.router.plug_mut();
        let on = plug.is_on();
        let on_time_ms = plug.on_time_ms();
        let network = (on != self.attribute_on).then_some(on);
        let correction = self.router.local_mut().with_control(|control, now_ms| {
            let correction = control.exchange_relay(now_ms, network);
            // The interrupt ends the time limit even if this loop does not
            // come back in time.
            control.limit_on_time(now_ms, on_time_ms);
            correction
        });
        self.attribute_on = correction.unwrap_or(on);
        if self.attribute_on != on {
            self.router.plug_mut().local_set_on(self.attribute_on);
        }
    }

    /// Store what changed, and have erased sectors ready for what comes.
    /// `at_once` before a step that must not run on an older record. Returns the
    /// meter's newest sample, if there is one.
    fn store(&mut self, at_once: bool) -> Result<Option<ElectricalSample>, PlugRouterError> {
        // Before the reading is taken, so that it is part of the energy.
        let energy_is_measured = self
            .router
            .local_mut()
            .with_control(|control, _| control.guard().is_measured());
        let sample = self.meter.take_sample();
        if let Some(sample) = sample {
            self.router.plug_mut().update_sample(sample);
        }
        let state = MainLoopState {
            start_up: StartUp::from_attribute(self.router.plug_mut().start_up()),
            energy_uwh: self.meter.total_energy_uwh(),
            energy_is_measured,
        };
        let local = self.router.local_mut();
        loop {
            match local.with_control(|control, now_ms| control.store(now_ms, state, at_once))? {
                Stored::Done => break,
                Stored::MeterAnswers => {}
                Stored::NoRoom if at_once => {
                    local.with_control(|control, now_ms| control.make_room(now_ms, true))?;
                }
                Stored::NoRoom => break,
            }
        }
        local.with_control(|control, now_ms| control.make_room(now_ms, false))?;
        self.router.prepare_journals();
        Ok(sample)
    }

    /// A node that waits for a long press after a Leave is dark instead of
    /// showing the generic "starting" blink.
    fn publish_waiting_node(&mut self) {
        if self.router.awaiting_commissioning_request() {
            self.router
                .local_mut()
                .with_control(|control, _| control.set_network_status(NetworkStatus::Offline));
        }
    }

    fn factory_reset_due(&mut self) -> bool {
        let requested = self
            .router
            .local_mut()
            .with_control(|control, _| control.take_reset_request());
        requested || self.router.factory_reset_pending()
    }

    /// Relay off and default settings, store that, then reset the network
    /// state. A latched fault stays: only a short press clears it.
    async fn factory_reset(&mut self) -> Result<(), PlugRouterError> {
        self.router.local_mut().with_control(|control, _| {
            control.hold_for_reset();
            control.set_network_status(NetworkStatus::Searching);
        });
        self.exchange_relay();
        self.router.plug_mut().set_start_up(StartUp::Previous as u8);
        self.store(true)?;
        self.router.urgent_factory_reset_frontend().await?;
        self.router
            .local_mut()
            .with_control(|control, _| control.finish_reset());
        self.publish_waiting_node();
        Ok(())
    }

    async fn initialize(&mut self) -> Result<(), PlugRouterError> {
        if self.initialized {
            return Err(PlugRouterError::AlreadyInitialized);
        }
        self.initialized = true;
        self.router.initialize_frontend().await?;
        self.exchange_relay();
        self.store(false)?;
        if self.factory_reset_due() {
            self.factory_reset().await?;
        }
        self.publish_waiting_node();
        Ok(())
    }

    async fn step(&mut self) -> Result<PlugStepOutcome, PlugRouterError> {
        if !self.initialized {
            return Err(PlugRouterError::NotInitialized);
        }

        // Before the network step below, which can block for a long time.
        self.exchange_relay();
        let mut sample = self.store(false)?;
        if self.factory_reset_due() {
            self.factory_reset().await?;
            return Ok(PlugStepOutcome {
                network: StepEvents::default(),
                sample: None,
                fault: self.fault(),
                factory_reset: true,
            });
        }

        self.router
            .local_mut()
            .with_control(|control, now_ms| control.note_main_loop(now_ms));

        let network = self.router.step_frontend().await?;
        self.publish_waiting_node();

        let basic_reset = network.iter().any(|event| {
            matches!(
                event,
                zigbee_runtime::event_loop::StackEvent::BasicResetToFactoryDefaults
            )
        });
        if basic_reset {
            self.router.plug_mut().local_set_on(false);
        }
        let elapsed_deciseconds =
            self.clock.now_ms().wrapping_sub(self.hundred_ms_anchor) / ON_OFF_TICK_MS;
        if elapsed_deciseconds != 0 {
            self.hundred_ms_anchor = self
                .hundred_ms_anchor
                .wrapping_add(elapsed_deciseconds * ON_OFF_TICK_MS);
            self.router.plug_mut().tick_on_off_by(elapsed_deciseconds);
        }
        self.exchange_relay();
        // A reset below stores its own record first.
        let factory_reset = self.factory_reset_due();
        if factory_reset {
            self.factory_reset().await?;
        } else {
            sample = self.store(false)?.or(sample);
        }
        Ok(PlugStepOutcome {
            network,
            sample,
            fault: self.fault(),
            factory_reset,
        })
    }

    /// See [`PlugRouterApp::fatal`].
    async fn fatal(&mut self, error: PlugRouterError) -> ! {
        self.router
            .local_mut()
            .with_control(|control, now_ms| control.shut_down(now_ms));
        // Every use of the control service tries again.
        while !self
            .router
            .local_mut()
            .with_control(|control, _| control.is_secured())
        {
            let mut polled = false;
            poll_fn(|context| {
                if core::mem::replace(&mut polled, true) {
                    return Poll::Ready(());
                }
                context.waker().wake_by_ref();
                Poll::Pending
            })
            .await;
        }
        self.router.fatal_frontend(error.into()).await
    }
}

/// Child-capable smart-plug frontend for MACs with audited parent support.
///
/// The TLSR8258 products use it. `A` selects durable APS tables
/// (`router_app::PersistentApsTables`).
#[cfg(feature = "router")]
pub struct PlugRouterApp<'a, M, S, C, L, Sv, D, Me, Cl, A = NoApsTables>
where
    M: ParentMacDriver,
    S: SecurityStateStore + SpareSector,
    C: ChildTableStore + SpareSector,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    Cl: PlugClock,
    A: ApsTableLifecycle<M, S, PlugProfile, Router>,
{
    core: ParentPlugCore<'a, M, S, C, L, Sv, D, Me, Cl, A>,
}

#[cfg(feature = "router")]
impl<'a, M, S, C, L, Sv, D, Me, Cl, A> PlugRouterApp<'a, M, S, C, L, Sv, D, Me, Cl, A>
where
    M: ParentMacDriver,
    S: SecurityStateStore + SpareSector,
    C: ChildTableStore + SpareSector,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    Cl: PlugClock,
    A: ApsTableLifecycle<M, S, PlugProfile, Router>,
{
    /// See [`PlugStepOutcome`] for what a step reports. The control interrupt
    /// must run before this.
    pub fn new(router: PlugParent<'a, M, S, C, L, Sv, D, A>, meter: Me, clock: Cl) -> Self {
        Self {
            core: PlugCore::new(router, meter, clock),
        }
    }

    pub const fn router(&self) -> &PlugParent<'a, M, S, C, L, Sv, D, A> {
        &self.core.router
    }

    pub fn router_mut(&mut self) -> &mut PlugParent<'a, M, S, C, L, Sv, D, A> {
        &mut self.core.router
    }

    pub fn meter(&self) -> &Me {
        self.core.meter()
    }

    pub fn meter_mut(&mut self) -> &mut Me {
        self.core.meter_mut()
    }

    pub fn clock_mut(&mut self) -> &mut Cl {
        self.core.clock_mut()
    }

    /// The latched fault, if any.
    pub fn fault(&mut self) -> Option<Fault> {
        self.core.fault()
    }

    pub async fn initialize(&mut self) -> Result<(), PlugRouterError> {
        self.core.initialize().await
    }

    pub async fn step(&mut self) -> Result<PlugStepOutcome, PlugRouterError> {
        self.core.step().await
    }

    /// End after an error of [`Self::initialize`] or [`Self::step`]: open the
    /// relay for good, withdraw the stored permit to close it, and only then
    /// do what the router does after an error: receiver off, a pause
    /// ([`router_app::FAULT_RESET_PAUSE_US`]), [`Supervisor::reset`].
    ///
    /// This is no pass of the main loop: if the flash keeps refusing the
    /// withdrawal, the control interrupt stops feeding the watchdog.
    pub async fn fatal(&mut self, error: PlugRouterError) -> ! {
        self.core.fatal(error).await
    }
}

/// Conformant always-on End Device smart-plug frontend.
///
/// It owns the exact same private plug behavior core as the parent-router
/// frontend,
/// but does not advertise routing or child capability.
pub struct AlwaysOnEndDevicePlugApp<'a, M, S, L, Sv, D, Me, Cl>
where
    M: MacDriver,
    S: SecurityStateStore + SpareSector,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    Cl: PlugClock,
{
    core: EndDevicePlugCore<'a, M, S, L, Sv, D, Me, Cl>,
}

impl<'a, M, S, L, Sv, D, Me, Cl> AlwaysOnEndDevicePlugApp<'a, M, S, L, Sv, D, Me, Cl>
where
    M: MacDriver,
    S: SecurityStateStore + SpareSector,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    Cl: PlugClock,
{
    /// See [`PlugStepOutcome`] for what a step reports. The control interrupt
    /// must run before this.
    pub fn new(end_device: PlugEndDevice<'a, M, S, L, Sv, D>, meter: Me, clock: Cl) -> Self {
        Self {
            core: PlugCore::new(end_device, meter, clock),
        }
    }

    pub const fn end_device(&self) -> &PlugEndDevice<'a, M, S, L, Sv, D> {
        &self.core.router
    }

    pub fn end_device_mut(&mut self) -> &mut PlugEndDevice<'a, M, S, L, Sv, D> {
        &mut self.core.router
    }

    pub fn meter(&self) -> &Me {
        self.core.meter()
    }

    pub fn meter_mut(&mut self) -> &mut Me {
        self.core.meter_mut()
    }

    pub fn clock_mut(&mut self) -> &mut Cl {
        self.core.clock_mut()
    }

    /// The latched fault, if any.
    pub fn fault(&mut self) -> Option<Fault> {
        self.core.fault()
    }

    pub async fn initialize(&mut self) -> Result<(), PlugRouterError> {
        self.core.initialize().await
    }

    pub async fn step(&mut self) -> Result<PlugStepOutcome, PlugRouterError> {
        self.core.step().await
    }

    /// End after an error of [`Self::initialize`] or [`Self::step`]: open the
    /// relay for good, withdraw the stored permit to close it, and only then
    /// do what the router does after an error: receiver off, a pause
    /// ([`router_app::FAULT_RESET_PAUSE_US`]), [`Supervisor::reset`].
    ///
    /// This is no pass of the main loop: if the flash keeps refusing the
    /// withdrawal, the control interrupt stops feeding the watchdog.
    pub async fn fatal(&mut self, error: PlugRouterError) -> ! {
        self.core.fatal(error).await
    }
}
