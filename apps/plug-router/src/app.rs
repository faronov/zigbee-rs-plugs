//! Smart-plug state machine layered on a statically selected router frontend.

use core::future::Future;

use router_app::{AlwaysOnEndDeviceApp, Diagnostics, RouterAppError, StepEvents, Supervisor};
#[cfg(feature = "router")]
use router_app::{ApsTableLifecycle, NoApsTables, NoObserver, ParentRouterApp};
use zigbee_mac::MacDriver;
#[cfg(feature = "router")]
use zigbee_mac::ParentMacDriver;
use zigbee_plug_controller::NetworkStatus;
use zigbee_plug_core::{ElectricalSample, Fault, PlugSettings, StartupCause};
use zigbee_plug_profile::ZigbeePlug;
#[cfg(feature = "router")]
use zigbee_runtime::child_store::ChildTableStore;
use zigbee_runtime::nv_storage::{NvError, NvStorage};
use zigbee_runtime::profile::DeviceProfile;
#[cfg(feature = "router")]
use zigbee_runtime::role::Router;
use zigbee_runtime::security_store::SecurityStateStore;

use crate::capabilities::{LocalControl, PlugClock};
use crate::meter::MeterService;
use crate::persistence::{AppStateCheckpoint, CheckpointOutcome, PlugState};
use crate::status::PlugStatus;

const ON_OFF_TICK_MS: u32 = 100;

type PlugProfile = DeviceProfile<ZigbeePlug>;
#[cfg(feature = "router")]
type PlugParent<'a, M, S, C, L, Sv, D, A> =
    ParentRouterApp<'a, M, S, PlugProfile, C, PlugStatus<L>, Sv, D, NoObserver, A>;
type PlugEndDevice<'a, M, S, L, Sv, D> =
    AlwaysOnEndDeviceApp<'a, M, S, PlugProfile, PlugStatus<L>, Sv, D>;
#[cfg(feature = "router")]
type ParentPlugCore<'a, M, S, C, L, Sv, D, Me, N, Cl, A> =
    PlugCore<PlugParent<'a, M, S, C, L, Sv, D, A>, Me, N, Cl>;
type EndDevicePlugCore<'a, M, S, L, Sv, D, Me, N, Cl> =
    PlugCore<PlugEndDevice<'a, M, S, L, Sv, D>, Me, N, Cl>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlugRouterError {
    AlreadyInitialized,
    NotInitialized,
    Router(RouterAppError),
    AppState(NvError),
}

impl From<RouterAppError> for PlugRouterError {
    fn from(error: RouterAppError) -> Self {
        Self::Router(error)
    }
}

impl From<NvError> for PlugRouterError {
    fn from(error: NvError) -> Self {
        Self::AppState(error)
    }
}

#[derive(Debug)]
pub struct PlugStepOutcome {
    pub network: StepEvents,
    pub sample: Option<ElectricalSample>,
    pub fault: Option<Fault>,
    pub checkpoint: CheckpointOutcome,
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
}

#[cfg(feature = "router")]
impl<'a, M, S, C, L, Sv, D, A> PlugNetworkFrontend for PlugParent<'a, M, S, C, L, Sv, D, A>
where
    M: ParentMacDriver,
    S: SecurityStateStore,
    C: ChildTableStore,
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
}

impl<'a, M, S, L, Sv, D> PlugNetworkFrontend for PlugEndDevice<'a, M, S, L, Sv, D>
where
    M: MacDriver,
    S: SecurityStateStore,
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
}

/// The single implementation of plug behavior shared by parent-router and
/// always-on End Device frontends.
struct PlugCore<R, Me, N, Cl>
where
    R: PlugNetworkFrontend,
    Me: MeterService,
    N: NvStorage,
    Cl: PlugClock,
{
    router: R,
    meter: Me,
    app_state: N,
    checkpoint: AppStateCheckpoint,
    clock: Cl,
    hundred_ms_anchor: u32,
    /// OnOff as last exchanged with the control service.
    attribute_on: bool,
    initialized: bool,
}

impl<R, Me, N, Cl> PlugCore<R, Me, N, Cl>
where
    R: PlugNetworkFrontend,
    Me: MeterService,
    N: NvStorage,
    Cl: PlugClock,
{
    /// The control interrupt must already run: it has to see meter readings
    /// before it may close the relay again.
    fn new(
        mut router: R,
        settings: PlugSettings,
        mut meter: Me,
        mut app_state: N,
        mut clock: Cl,
        cause: StartupCause,
    ) -> Result<Self, PlugRouterError> {
        let now_ms = clock.now_ms();
        let (checkpoint, restored) = AppStateCheckpoint::restore(&mut app_state, cause, now_ms)?;
        meter.restore_energy_uwh(restored.energy_uwh);

        let plug = router.plug_mut();
        plug.apply_startup_on_off(settings.startup_relay(restored.relay_on));
        if restored.fault.is_some() && plug.is_on() {
            plug.local_set_on(false);
        }
        let attribute_on = plug.is_on();
        router.local_mut().with_control(|control, control_ms| {
            control.restore(control_ms, attribute_on, restored.fault);
        });

        let mut core = Self {
            router,
            meter,
            app_state,
            checkpoint,
            clock,
            hundred_ms_anchor: now_ms,
            attribute_on,
            initialized: false,
        };
        // Before anything that can hang: count this start.
        core.write_checkpoint()?;
        Ok(core)
    }

    fn meter(&self) -> &Me {
        &self.meter
    }

    fn meter_mut(&mut self) -> &mut Me {
        &mut self.meter
    }

    fn app_state(&self) -> &N {
        &self.app_state
    }

    fn app_state_mut(&mut self) -> &mut N {
        &mut self.app_state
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
        let on = self.router.plug_mut().is_on();
        let network = (on != self.attribute_on).then_some(on);
        let correction = self
            .router
            .local_mut()
            .with_control(|control, now_ms| control.exchange_relay(now_ms, network));
        self.attribute_on = correction.unwrap_or(on);
        if self.attribute_on != on {
            self.router.plug_mut().local_set_on(self.attribute_on);
        }
    }

    fn write_checkpoint(&mut self) -> Result<CheckpointOutcome, PlugRouterError> {
        let energy_uwh = self.meter.total_energy_uwh();
        let state = self.router.local_mut().with_control(|control, _| {
            let guard = control.guard();
            PlugState {
                relay_on: guard.wants_on(),
                fault: guard.fault(),
                at_risk: guard.at_risk(),
                energy_uwh,
            }
        });
        let now_ms = self.clock.now_ms();
        Ok(self
            .checkpoint
            .maybe_write(&mut self.app_state, now_ms, state)?)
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

    /// Relay off, store that, then reset the network state. A latched fault
    /// stays: only a short press clears it.
    async fn factory_reset(&mut self) -> Result<CheckpointOutcome, PlugRouterError> {
        self.router.local_mut().with_control(|control, _| {
            control.hold_for_reset();
            control.set_network_status(NetworkStatus::Searching);
        });
        self.exchange_relay();
        let checkpoint = self.write_checkpoint()?;
        self.router.urgent_factory_reset_frontend().await?;
        self.router
            .local_mut()
            .with_control(|control, _| control.finish_reset());
        self.publish_waiting_node();
        Ok(checkpoint)
    }

    async fn initialize(&mut self) -> Result<(), PlugRouterError> {
        if self.initialized {
            return Err(PlugRouterError::AlreadyInitialized);
        }
        self.initialized = true;
        self.router.initialize_frontend().await?;
        self.exchange_relay();
        self.write_checkpoint()?;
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

        // Store a trip or an exceeded limit before the network step below,
        // which can block for a long time.
        self.exchange_relay();
        let mut checkpoint = self.write_checkpoint()?;
        if self.factory_reset_due() {
            let checkpoint = self.factory_reset().await?;
            return Ok(PlugStepOutcome {
                network: StepEvents::default(),
                sample: None,
                fault: self.fault(),
                checkpoint,
                factory_reset: true,
            });
        }

        let sample = self.meter.take_sample();
        if let Some(sample) = sample {
            self.router.plug_mut().update_sample(sample);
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
        if self.write_checkpoint()? == CheckpointOutcome::Written {
            checkpoint = CheckpointOutcome::Written;
        }

        let factory_reset = self.factory_reset_due();
        if factory_reset {
            checkpoint = self.factory_reset().await?;
        }
        Ok(PlugStepOutcome {
            network,
            sample,
            fault: self.fault(),
            checkpoint,
            factory_reset,
        })
    }
}

/// Child-capable smart-plug frontend for MACs with audited parent support.
///
/// All six TLSR8258 products use it. `A` selects durable APS tables
/// (`router_app::PersistentApsTables`).
#[cfg(feature = "router")]
pub struct PlugRouterApp<'a, M, S, C, L, Sv, D, Me, N, Cl, A = NoApsTables>
where
    M: ParentMacDriver,
    S: SecurityStateStore,
    C: ChildTableStore,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    N: NvStorage,
    Cl: PlugClock,
    A: ApsTableLifecycle<M, S, PlugProfile, Router>,
{
    core: ParentPlugCore<'a, M, S, C, L, Sv, D, Me, N, Cl, A>,
}

#[cfg(feature = "router")]
impl<'a, M, S, C, L, Sv, D, Me, N, Cl, A> PlugRouterApp<'a, M, S, C, L, Sv, D, Me, N, Cl, A>
where
    M: ParentMacDriver,
    S: SecurityStateStore,
    C: ChildTableStore,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    N: NvStorage,
    Cl: PlugClock,
    A: ApsTableLifecycle<M, S, PlugProfile, Router>,
{
    /// See [`PlugStepOutcome`] for what a step reports. The control interrupt
    /// must run before this: the relay closes again only on its readings.
    pub fn new(
        router: PlugParent<'a, M, S, C, L, Sv, D, A>,
        settings: PlugSettings,
        meter: Me,
        app_state: N,
        clock: Cl,
        cause: StartupCause,
    ) -> Result<Self, PlugRouterError> {
        Ok(Self {
            core: PlugCore::new(router, settings, meter, app_state, clock, cause)?,
        })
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

    pub fn app_state(&self) -> &N {
        self.core.app_state()
    }

    pub fn app_state_mut(&mut self) -> &mut N {
        self.core.app_state_mut()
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
}

/// Conformant always-on End Device smart-plug frontend.
///
/// It owns the exact same private plug behavior core as the parent-router
/// frontend,
/// but does not advertise routing or child capability.
pub struct AlwaysOnEndDevicePlugApp<'a, M, S, L, Sv, D, Me, N, Cl>
where
    M: MacDriver,
    S: SecurityStateStore,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    N: NvStorage,
    Cl: PlugClock,
{
    core: EndDevicePlugCore<'a, M, S, L, Sv, D, Me, N, Cl>,
}

impl<'a, M, S, L, Sv, D, Me, N, Cl> AlwaysOnEndDevicePlugApp<'a, M, S, L, Sv, D, Me, N, Cl>
where
    M: MacDriver,
    S: SecurityStateStore,
    L: LocalControl,
    Sv: Supervisor,
    D: Diagnostics,
    Me: MeterService,
    N: NvStorage,
    Cl: PlugClock,
{
    /// See [`PlugStepOutcome`] for what a step reports. The control interrupt
    /// must run before this: the relay closes again only on its readings.
    pub fn new(
        end_device: PlugEndDevice<'a, M, S, L, Sv, D>,
        settings: PlugSettings,
        meter: Me,
        app_state: N,
        clock: Cl,
        cause: StartupCause,
    ) -> Result<Self, PlugRouterError> {
        Ok(Self {
            core: PlugCore::new(end_device, settings, meter, app_state, clock, cause)?,
        })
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

    pub fn app_state(&self) -> &N {
        self.core.app_state()
    }

    pub fn app_state_mut(&mut self) -> &mut N {
        self.core.app_state_mut()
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
}
