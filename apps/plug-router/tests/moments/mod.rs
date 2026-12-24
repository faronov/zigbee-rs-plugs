//! What decides when a journal may write: a stand-in, and a whole plug.
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use zigbee_plug_controller::{FlashWork, Moments, Search};
use zigbee_plug_core::Reading;
use zigbee_runtime::security_store::PersistentSecurityState;

use crate::common::{GOOD, Meter, Plug};

pub const SECTOR_B: u32 = 4096;

/// Stands for the control service: records every request, and refuses some.
#[derive(Clone, Default)]
pub struct Door {
    pub done: Rc<RefCell<Vec<FlashWork>>>,
    pub refused: Rc<RefCell<Vec<FlashWork>>>,
    /// Requests to refuse before the next one passes.
    pub waits: Rc<Cell<usize>>,
    pub never_ahead: Rc<Cell<bool>>,
}

impl Door {
    pub fn erases(&self) -> Vec<FlashWork> {
        let mut done = self.done.borrow().clone();
        done.retain(|work| *work != FlashWork::Page);
        done
    }
}

impl Moments for Door {
    fn run<R>(
        &mut self,
        work: FlashWork,
        _: &mut Search,
        step: &mut impl FnMut() -> R,
    ) -> Option<R> {
        let ahead = matches!(work, FlashWork::EraseAhead | FlashWork::EraseSoon);
        if ahead && self.never_ahead.get() {
            self.refused.borrow_mut().push(work);
            return None;
        }
        if let Some(left) = self.waits.get().checked_sub(1) {
            self.waits.set(left);
            self.refused.borrow_mut().push(work);
            return None;
        }
        self.done.borrow_mut().push(work);
        Some(step())
    }
}

/// A plug and its main loop. A refused request lets 10 ms pass. A page takes
/// 10 ms and an erase 0.8 s, in which nothing else runs.
#[derive(Clone)]
pub struct Heater {
    pub plug: Rc<RefCell<Plug>>,
    pub erases: Rc<Cell<u32>>,
    /// How often the main loop had to wait.
    pub waits: Rc<Cell<u32>>,
}

impl Heater {
    pub fn new(plug: Plug) -> Self {
        Self {
            plug: Rc::new(RefCell::new(plug)),
            erases: Rc::default(),
            waits: Rc::default(),
        }
    }

    pub fn interrupt(plug: &mut Plug) {
        plug.interrupt();
        // The answer comes in just before every full second.
        plug.service.note_meter(plug.now_ms % 1_000 >= 930);
    }

    /// Time from the call of a store to its return.
    pub fn time<R>(&self, store: impl FnOnce() -> R) -> u32 {
        let start_ms = self.plug.borrow().now_ms;
        store();
        self.plug.borrow().now_ms - start_ms
    }
}

impl Moments for Heater {
    fn run<R>(
        &mut self,
        work: FlashWork,
        search: &mut Search,
        step: &mut impl FnMut() -> R,
    ) -> Option<R> {
        let plug = &mut *self.plug.borrow_mut();
        if !plug.service.allows(plug.now_ms, work, search) {
            if work == FlashWork::EraseNow || work == FlashWork::Page {
                self.waits.set(self.waits.get() + 1);
                Self::interrupt(plug);
            }
            return None;
        }
        let result = step();
        plug.now_ms += if work == FlashWork::Page {
            10
        } else {
            self.erases.set(self.erases.get() + 1);
            800
        };
        Some(result)
    }
}

pub fn load(current_ma: u32) -> Meter {
    Meter::Reads(Reading {
        current_ma,
        active_power_mw: current_ma as i32 * 230,
        ..GOOD
    })
}

/// A router in a network, up to frame `counter`.
pub fn state(counter: u32) -> PersistentSecurityState {
    let mut state = PersistentSecurityState::empty();
    state.commissioned = true;
    state.extended_pan_id = [0xBB; 8];
    state.pan_id = 0x1234;
    state.short_address = 0x5678;
    state.ieee_address = [0x11; 8];
    state.channel = 15;
    state.update_id_valid = true;
    state.network_key = [0x42; 16];
    state.global_counter_limit = counter;
    state.tclk_present = true;
    state.trust_center_address = [0xCC; 8];
    state.trust_center_link_key = [0x5A; 16];
    state.tclk_counter_limit = 0x400;
    state
}
