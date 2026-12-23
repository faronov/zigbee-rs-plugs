//! The stored plug state: relay, energy, and what must survive a restart for
//! the safety of the load.

use zigbee_plug_core::{Fault, PlugStateRecord, StartupCause, StoredSafety};
use zigbee_runtime::nv_storage::{NvError, NvItemId, NvStorage};

const SLOT: NvItemId = NvItemId::AppEndpoint1;

pub const APP_STATE_CHECKPOINT_INTERVAL_MS: u32 = 60_000;
/// Watchdog resets, without [`NORMAL_RUNNING_MS`] in between, after which the
/// relay stays off.
pub const MAX_WATCHDOG_RESETS: u8 = 3;
/// Running time without a fault that forgives earlier watchdog resets.
pub const NORMAL_RUNNING_MS: u32 = 3_600_000;

/// What the plug starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppStateRestore {
    pub relay_on: bool,
    /// Keeps the relay off until the button is pressed.
    pub fault: Option<Fault>,
    pub energy_uwh: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointOutcome {
    Unchanged,
    Written,
}

/// The live values a checkpoint stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlugState {
    pub relay_on: bool,
    pub fault: Option<Fault>,
    pub at_risk: bool,
    pub energy_uwh: u64,
}

/// Decides when the record is written. A change of relay or safety state is
/// written at once, energy every minute.
pub struct AppStateCheckpoint {
    written: PlugStateRecord,
    last_written_ms: u32,
    has_written: bool,
    /// Since when the plug runs without a fault.
    normal_since_ms: u32,
}

impl AppStateCheckpoint {
    /// Read the stored state and decide how to start.
    ///
    /// The relay returns to its previous state only if no fault was latched
    /// and no limit was exceeded. A record that exists but cannot be used is a
    /// fault of its own; only a store that never held one is a first start.
    /// Hardware errors are returned.
    ///
    /// The caller stores the result before anything that can block, so every
    /// watchdog reset is counted even if the next one follows at once.
    pub fn restore<N: NvStorage>(
        store: &mut N,
        cause: StartupCause,
        now_ms: u32,
    ) -> Result<(Self, AppStateRestore), NvError> {
        let mut bytes = [0u8; PlugStateRecord::LEN];
        let read = match store.read(SLOT, &mut bytes) {
            Ok(PlugStateRecord::LEN) => PlugStateRecord::decode(bytes).ok(),
            Ok(_) | Err(NvError::Corrupt | NvError::BufferTooSmall) => None,
            Err(NvError::NotFound) => Some(PlugStateRecord {
                sequence: 0,
                relay_on: false,
                safety: StoredSafety::default(),
                energy_uwh: 0,
            }),
            Err(error) => return Err(error),
        };
        let mut record = read.unwrap_or(PlugStateRecord {
            sequence: 0,
            relay_on: false,
            safety: StoredSafety {
                fault: Some(Fault::StateUnreadable),
                ..StoredSafety::default()
            },
            energy_uwh: 0,
        });

        let mut at_risk = record.safety.at_risk;
        if let StartupCause::WatchdogReset {
            fault,
            at_risk: was_at_risk,
        } = cause
        {
            // The interrupt's own note may be newer than the stored record.
            record.safety.fault = record.safety.fault.or(fault);
            at_risk |= was_at_risk;
            record.safety.watchdog_resets = record.safety.watchdog_resets.saturating_add(1);
        }
        if at_risk {
            record
                .safety
                .fault
                .get_or_insert(Fault::InterruptedViolation);
        }
        if record.safety.watchdog_resets >= MAX_WATCHDOG_RESETS {
            record.safety.fault.get_or_insert(Fault::RepeatedResets);
        }
        record.safety.at_risk = false;
        record.relay_on &= record.safety.fault.is_none();

        Ok((
            Self {
                written: record,
                last_written_ms: now_ms,
                has_written: false,
                normal_since_ms: now_ms,
            },
            AppStateRestore {
                relay_on: record.relay_on,
                fault: record.safety.fault,
                energy_uwh: record.energy_uwh,
            },
        ))
    }

    pub fn maybe_write<N: NvStorage>(
        &mut self,
        store: &mut N,
        now_ms: u32,
        state: PlugState,
    ) -> Result<CheckpointOutcome, NvError> {
        let mut safety = StoredSafety {
            fault: state.fault,
            at_risk: state.at_risk,
            watchdog_resets: self.written.safety.watchdog_resets,
        };
        if state.fault.is_some() || self.written.safety.fault.is_some() {
            self.normal_since_ms = now_ms;
        }
        let acknowledged = self.written.safety.fault.is_some() && state.fault.is_none();
        if acknowledged || now_ms.wrapping_sub(self.normal_since_ms) >= NORMAL_RUNNING_MS {
            safety.watchdog_resets = 0;
            self.normal_since_ms = now_ms;
        }

        let changed = !self.has_written
            || state.relay_on != self.written.relay_on
            || safety != self.written.safety;
        if !changed && now_ms.wrapping_sub(self.last_written_ms) < APP_STATE_CHECKPOINT_INTERVAL_MS
        {
            return Ok(CheckpointOutcome::Unchanged);
        }

        let record = PlugStateRecord {
            sequence: self.written.sequence.wrapping_add(1),
            relay_on: state.relay_on,
            safety,
            energy_uwh: state.energy_uwh,
        };
        store.write(SLOT, &record.encode())?;
        self.written = record;
        self.last_written_ms = now_ms;
        self.has_written = true;
        Ok(CheckpointOutcome::Written)
    }

    pub const fn sequence(&self) -> u32 {
        self.written.sequence
    }
}
