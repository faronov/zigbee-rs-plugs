//! NOR flash that can lose power, and a plug around it.
#![allow(dead_code)]

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use zigbee_plug_controller::{
    ControlService, FlashWork, MainLoopState, Outputs, Search, StartUp, Stored,
};
use zigbee_plug_core::{Fault, ProtectionConfig, Reading, RetainedMark};

pub const SECTOR: usize = 4096;

#[derive(Debug)]
pub struct PowerCut;

impl NorFlashError for PowerCut {
    fn kind(&self) -> NorFlashErrorKind {
        NorFlashErrorKind::Other
    }
}

/// What a flash call does instead of its work, while the power stays on.
#[derive(Clone, Copy, Debug)]
pub enum Glitch {
    /// Reads fail.
    Unreadable,
    /// Writes are refused, as by a supply voltage check.
    Refused,
    /// Writes and erases do nothing and report no error, as on a locked chip.
    Locked,
    /// Writes clear so many bits and then report an error.
    Partial(usize),
}

/// A step is one bit cleared by a write, or 256 bytes of an erase.
#[derive(Clone)]
pub struct Nor {
    pub bytes: Vec<u8>,
    /// Bytes that a write has touched since the last erase, also with 0xFF.
    pub programmed: Vec<bool>,
    pub steps_left: usize,
    pub erases: usize,
    /// The same for each sector.
    pub wear: Vec<usize>,
    pub writes: usize,
    /// Calls so far, and those that go wrong.
    pub calls: usize,
    pub glitch: Option<(Range<usize>, Glitch)>,
    /// This sector ignores every erase and write without a word.
    pub stuck: Option<usize>,
    /// So many more reads of it look erased.
    pub blank_reads: usize,
}

impl Nor {
    pub fn new() -> Self {
        Self::with_sectors(2)
    }

    pub fn with_sectors(count: usize) -> Self {
        Self {
            bytes: vec![0xFF; count * SECTOR],
            programmed: vec![false; count * SECTOR],
            steps_left: usize::MAX,
            erases: 0,
            wear: vec![0; count],
            writes: 0,
            calls: 0,
            glitch: None,
            stuck: None,
            blank_reads: 0,
        }
    }

    fn powered(&self) -> Self {
        Self {
            steps_left: usize::MAX,
            glitch: None,
            ..self.clone()
        }
    }

    fn glitch(&mut self) -> Option<Glitch> {
        self.calls += 1;
        let (calls, glitch) = self.glitch.as_ref()?;
        calls.contains(&(self.calls - 1)).then_some(*glitch)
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

    /// Let `count` calls go wrong, after `skip` more.
    pub fn go_wrong(&self, glitch: Glitch, skip: usize, count: usize) {
        let nor = &mut *self.0.borrow_mut();
        let first = nor.calls + skip;
        nor.glitch = Some((first..first.saturating_add(count), glitch));
    }

    pub fn recover(&self) {
        self.0.borrow_mut().glitch = None;
    }

    /// Writes and erases so far.
    pub fn writes(&self) -> (usize, usize) {
        let nor = self.0.borrow();
        (nor.writes, nor.erases)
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
        let nor = &mut *self.0.borrow_mut();
        if matches!(nor.glitch(), Some(Glitch::Unreadable)) {
            return Err(PowerCut);
        }
        let start = offset as usize;
        bytes.copy_from_slice(&nor.bytes[start..start + bytes.len()]);
        if nor.stuck == Some(start / SECTOR) && nor.blank_reads > 0 {
            nor.blank_reads -= 1;
            bytes.fill(0xFF);
        }
        Ok(())
    }

    fn capacity(&self) -> usize {
        self.0.borrow().bytes.len()
    }
}

impl NorFlash for Flash {
    // As strict as the EFR32: whole words, each programmed once.
    const WRITE_SIZE: usize = 4;
    const ERASE_SIZE: usize = SECTOR;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), PowerCut> {
        assert!(from.is_multiple_of(SECTOR as u32) && to == from + SECTOR as u32);
        let nor = &mut *self.0.borrow_mut();
        if nor.steps_left == 0 {
            return Err(PowerCut);
        }
        nor.erases += 1;
        nor.wear[from as usize / SECTOR] += 1;
        if nor.stuck == Some(from as usize / SECTOR) {
            return Ok(());
        }
        if matches!(nor.glitch(), Some(Glitch::Locked)) {
            return Ok(());
        }
        for start in (from as usize..to as usize).step_by(256) {
            nor.step()?;
            nor.bytes[start..start + 256].fill(0xFF);
            nor.programmed[start..start + 256].fill(false);
        }
        Ok(())
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), PowerCut> {
        assert!(offset.is_multiple_of(4) && bytes.len().is_multiple_of(4));
        self.program(offset, bytes)
    }
}

impl Flash {
    /// Every byte once, because no datasheet promises more, and from SRAM: the
    /// TLSR8258 cannot read a constant from the flash that it programs.
    fn program(&self, offset: u32, bytes: &[u8]) -> Result<(), PowerCut> {
        assert!(is_on_the_stack(bytes), "the source is not in SRAM");
        let nor = &mut *self.0.borrow_mut();
        nor.writes += 1;
        if nor.stuck == Some(offset as usize / SECTOR) {
            return Ok(());
        }
        if nor.steps_left == 0 {
            return Err(PowerCut);
        }
        let mut bits_left = match nor.glitch() {
            Some(Glitch::Refused) => return Err(PowerCut),
            Some(Glitch::Locked) => return Ok(()),
            Some(Glitch::Partial(bits)) => bits,
            _ => usize::MAX,
        };
        let start = offset as usize;
        for index in 0..bytes.len() {
            assert!(!nor.programmed[start + index], "programmed twice");
        }
        for (index, &value) in bytes.iter().enumerate() {
            for bit in 0..8 {
                if value & (1 << bit) == 0 {
                    bits_left = bits_left.checked_sub(1).ok_or(PowerCut)?;
                    nor.step()?;
                    nor.programmed[start + index] = true;
                    nor.bytes[start + index] &= !(1 << bit);
                }
            }
        }
        nor.programmed[start..start + bytes.len()].fill(true);
        Ok(())
    }
}

/// Constants lie far away from the stack of a test thread, which has 2 MiB.
fn is_on_the_stack(bytes: &[u8]) -> bool {
    let here = 0u8;
    (&raw const here).addr().abs_diff(bytes.as_ptr().addr()) < 2 << 20
}

/// The same flash as the TLSR8258 uses it, with single bytes.
#[derive(Clone)]
pub struct ByteFlash(pub Flash);

impl ErrorType for ByteFlash {
    type Error = PowerCut;
}

impl ReadNorFlash for ByteFlash {
    const READ_SIZE: usize = 1;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), PowerCut> {
        self.0.read(offset, bytes)
    }

    fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl NorFlash for ByteFlash {
    const WRITE_SIZE: usize = 1;
    const ERASE_SIZE: usize = SECTOR;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), PowerCut> {
        self.0.erase(from, to)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), PowerCut> {
        assert_eq!(offset / 256, (offset + bytes.len() as u32 - 1) / 256);
        self.0.program(offset, bytes)
    }
}

pub const GOOD: Reading = Reading {
    voltage_mv: 230_000,
    current_ma: 1_000,
    active_power_mw: 230_000,
    suspect: false,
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
    suspect: false,
};
pub const SURGE: Reading = Reading {
    voltage_mv: 265_000,
    ..GOOD
};

#[derive(Clone, Copy)]
pub enum Meter {
    Reads(Reading),
    Contradicts,
    /// The link has confirmed a broken meter.
    Broken,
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
    pub pressed: bool,
    pub search: Search,
    /// Full second of the last reading.
    read_s: u32,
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
        Self::start_on(Flash::new(remains.flash.clone()), remains, meter)
    }

    pub fn start_on(flash: Flash, remains: &Remains, meter: Meter) -> Self {
        let cause = RetainedMark::startup_cause(remains.watchdog, remains.mark);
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
                energy_is_measured: true,
            },
            mark: RetainedMark::OTHER,
            outputs: Outputs {
                relay_on: false,
                led_on: false,
                feed_watchdog: true,
                clean: false,
            },
            pressed: false,
            search: Search::new(),
            read_s: 0,
        }
    }

    /// Ask for the only journal of this plug.
    pub fn allows(&mut self, work: FlashWork) -> bool {
        self.service.allows(self.now_ms, work, &mut self.search)
    }

    pub fn relay_on(&self) -> bool {
        self.outputs.relay_on
    }

    pub fn interrupt(&mut self) {
        self.now_ms += 10;
        if self.now_ms / 1_000 != self.read_s {
            self.read_s = self.now_ms / 1_000;
            let guard = self.service.guard_mut();
            match self.meter {
                Meter::Reads(reading) => guard.on_reading(self.now_ms, reading),
                Meter::Contradicts => guard.on_implausible(false),
                Meter::Broken => guard.on_implausible(true),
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
        let _ = self.service.make_room(self.now_ms, false);
        self.service.secure(self.now_ms);
        self.service.note_main_loop(self.now_ms);
    }

    /// A record that does not wait. `false` if the flash refused it.
    pub fn store_now(&mut self) -> bool {
        self.service.store(self.now_ms, self.main_state, true) == Ok(Stored::Done)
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

    /// Restarts after fatal errors, on the same flash, until the main loop can
    /// store again.
    pub fn crash(&mut self) {
        for _ in 0..500 {
            let remains = Remains {
                flash: Nor::new(),
                mark: RetainedMark::OTHER,
                watchdog: true,
            };
            let cause = RetainedMark::startup_cause(remains.watchdog, remains.mark);
            let flash = self.flash.clone();
            // A flash that cannot be read halts the plug; the user cycles the
            // power until it can.
            if ControlService::start(ProtectionConfig::DEFAULT, flash.clone(), cause, 0).is_err() {
                continue;
            }
            *self = Self::start_on(flash, &remains, Meter::Reads(GOOD));
            self.run(200);
            if self.store_now() {
                return;
            }
        }
        panic!("the flash never recovered");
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
