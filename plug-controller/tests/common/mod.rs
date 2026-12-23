//! NOR flash that can lose power, and a plug around it.
#![allow(dead_code)]

use std::cell::RefCell;
use std::rc::Rc;

use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use zigbee_plug_controller::{ControlService, MainLoopState, Outputs, StartUp};
use zigbee_plug_core::{Fault, ProtectionConfig, Reading, RetainedMark};

pub const SECTOR: usize = 4096;

#[derive(Debug)]
pub struct PowerCut;

impl NorFlashError for PowerCut {
    fn kind(&self) -> NorFlashErrorKind {
        NorFlashErrorKind::Other
    }
}

/// A step is one bit cleared by a write, or 256 bytes of an erase.
#[derive(Clone)]
pub struct Nor {
    pub bytes: Vec<u8>,
    pub steps_left: usize,
    pub erases: usize,
}

impl Nor {
    pub fn new() -> Self {
        Self {
            bytes: vec![0xFF; 2 * SECTOR],
            steps_left: usize::MAX,
            erases: 0,
        }
    }

    fn powered(&self) -> Self {
        Self {
            steps_left: usize::MAX,
            ..self.clone()
        }
    }

    fn step(&mut self) -> Result<(), PowerCut> {
        self.steps_left = self.steps_left.checked_sub(1).ok_or(PowerCut)?;
        Ok(())
    }
}

/// A [`Nor`] that the plug uses and the test can still reach.
#[derive(Clone)]
pub struct Flash(pub Rc<RefCell<Nor>>);

impl Flash {
    pub fn new(nor: Nor) -> Self {
        Self(Rc::new(RefCell::new(nor)))
    }

    /// Cut the power after `steps` more steps.
    pub fn cut_after(&self, steps: usize) {
        self.0.borrow_mut().steps_left = steps;
    }

    /// The content as the next start finds it.
    pub fn content(&self) -> Nor {
        self.0.borrow().powered()
    }
}

impl ErrorType for Flash {
    type Error = PowerCut;
}

impl ReadNorFlash for Flash {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), PowerCut> {
        let start = offset as usize;
        bytes.copy_from_slice(&self.0.borrow().bytes[start..start + bytes.len()]);
        Ok(())
    }

    fn capacity(&self) -> usize {
        2 * SECTOR
    }
}

impl NorFlash for Flash {
    // As strict as the EFR32: whole words, each programmed once.
    const WRITE_SIZE: usize = 4;
    const ERASE_SIZE: usize = SECTOR;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), PowerCut> {
        assert!(from.is_multiple_of(SECTOR as u32) && to == from + SECTOR as u32);
        let nor = &mut *self.0.borrow_mut();
        nor.erases += 1;
        for start in (from as usize..to as usize).step_by(256) {
            nor.step()?;
            nor.bytes[start..start + 256].fill(0xFF);
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), PowerCut> {
        assert!(offset.is_multiple_of(4) && bytes.len().is_multiple_of(4));
        let nor = &mut *self.0.borrow_mut();
        if nor.steps_left == 0 {
            return Err(PowerCut);
        }
        let start = offset as usize;
        for (index, &value) in bytes.iter().enumerate() {
            assert_eq!(nor.bytes[start + index], 0xFF, "programmed twice");
            for bit in 0..8 {
                if value & (1 << bit) == 0 {
                    nor.step()?;
                    nor.bytes[start + index] &= !(1 << bit);
                }
            }
        }
        Ok(())
    }
}

pub const GOOD: Reading = Reading {
    voltage_mv: 230_000,
    current_ma: 1_000,
    active_power_mw: 230_000,
};
pub const OVERLOAD: Reading = Reading {
    current_ma: 20_000,
    active_power_mw: 4_600_000,
    ..GOOD
};
pub const SAG: Reading = Reading {
    voltage_mv: 170_000,
    ..GOOD
};
pub const SAG_AND_OVERLOAD: Reading = Reading {
    voltage_mv: 170_000,
    current_ma: 20_000,
    active_power_mw: 3_000_000,
};
pub const SURGE: Reading = Reading {
    voltage_mv: 265_000,
    ..GOOD
};

#[derive(Clone, Copy)]
pub enum Meter {
    Reads(Reading),
    Contradicts,
    Silent,
}

/// One life of a plug: the interrupt every 10 ms, a reading every second, and
/// the main loop every 50 ms unless it hangs.
pub struct Plug {
    pub service: ControlService<Flash>,
    pub flash: Flash,
    pub now_ms: u32,
    pub meter: Meter,
    pub main_loop: bool,
    pub main_state: MainLoopState,
    pub mark: [u8; 2],
    pub outputs: Outputs,
    pressed: bool,
}

/// What a plug leaves for its next life.
#[derive(Clone)]
pub struct Remains {
    pub flash: Nor,
    pub mark: [u8; 2],
    pub watchdog: bool,
}

impl Remains {
    pub fn new_plug() -> Self {
        Self {
            flash: Nor::new(),
            mark: [0; 2],
            watchdog: false,
        }
    }

    pub fn start(&self) -> Plug {
        Plug::start(self, Meter::Reads(GOOD))
    }

    /// Start with a healthy meter and run until every decision has fallen.
    pub fn relay_after_start(&self) -> (bool, Option<Fault>) {
        let mut plug = self.start();
        plug.run(5_000);
        (plug.relay_on(), plug.service.guard().fault())
    }
}

impl Plug {
    pub fn start(remains: &Remains, meter: Meter) -> Self {
        let cause = RetainedMark::startup_cause(remains.watchdog, remains.mark);
        let flash = Flash::new(remains.flash.clone());
        let service =
            ControlService::start(ProtectionConfig::DEFAULT, flash.clone(), cause, 0).unwrap();
        let start_up = service.stored().start_up;
        Self {
            service,
            flash,
            now_ms: 0,
            meter,
            main_loop: true,
            main_state: MainLoopState {
                start_up,
                energy_uwh: 0,
            },
            mark: RetainedMark::OTHER,
            outputs: Outputs {
                relay_on: false,
                led_on: false,
                feed_watchdog: true,
                clean: false,
            },
            pressed: false,
        }
    }

    pub fn relay_on(&self) -> bool {
        self.outputs.relay_on
    }

    pub fn interrupt(&mut self) {
        self.now_ms += 10;
        if self.now_ms.is_multiple_of(1_000) {
            let guard = self.service.guard_mut();
            match self.meter {
                Meter::Reads(reading) => guard.on_reading(self.now_ms, reading),
                Meter::Contradicts => guard.on_implausible(),
                Meter::Silent => guard.on_lost(),
            }
        }
        self.outputs = self.service.tick(self.now_ms, self.pressed);
        self.mark = RetainedMark::of(self.outputs.clean);
        self.service.secure(self.now_ms);
    }

    pub fn main_pass(&mut self) {
        let _ = self.service.exchange_relay(self.now_ms, None);
        // Power is gone if this fails.
        let _ = self.service.store(self.now_ms, self.main_state, false);
        self.service.note_main_loop(self.now_ms);
    }

    pub fn run(&mut self, duration_ms: u32) {
        for _ in 0..duration_ms / 10 {
            self.interrupt();
            if self.main_loop && self.now_ms.is_multiple_of(50) {
                self.main_pass();
            }
        }
    }

    pub fn press(&mut self, duration_ms: u32) {
        self.pressed = true;
        self.run(duration_ms);
        self.pressed = false;
        self.run(100);
    }

    /// An On or Off from the network, handled by the main loop.
    pub fn command(&mut self, on: bool) -> Option<bool> {
        // The platform opens and secures before it returns to the main loop.
        let correction = self.service.exchange_relay(self.now_ms, Some(on));
        self.outputs.relay_on &= self.service.guard().relay_on();
        self.service.secure(self.now_ms);
        correction
    }

    /// Switched on for `duration_ms`, with everything in order.
    pub fn on_for(duration_ms: u32) -> Self {
        let mut plug = Remains::new_plug().start();
        plug.run(3_000);
        assert_eq!(plug.command(true), None);
        plug.run(duration_ms);
        assert!(plug.relay_on());
        plug
    }

    pub fn power_cut(&self) -> Remains {
        Remains {
            flash: self.flash.content(),
            mark: [0; 2],
            watchdog: false,
        }
    }

    /// The main loop hangs until the watchdog resets the chip.
    pub fn hang(&mut self) -> Remains {
        self.main_loop = false;
        while self.outputs.feed_watchdog {
            self.run(10);
        }
        self.reset()
    }

    /// The watchdog resets the chip right now.
    pub fn reset(&self) -> Remains {
        Remains {
            flash: self.flash.content(),
            mark: self.mark,
            watchdog: true,
        }
    }

    pub fn set_start_up(&mut self, start_up: StartUp) {
        self.main_state.start_up = start_up;
    }
}
