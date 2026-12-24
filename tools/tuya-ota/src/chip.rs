//! As much of a TLSR8258 as its boot and flash code needs: the CPU, 64 KiB of
//! RAM, the flash controller, the system timer and the analog registers.
//!
//! The TC32 instruction set is ARM's Thumb with other top opcode bits and a few
//! additions, so instructions are translated and then executed as Thumb.

use crate::flash::{Flash, PowerCut};

pub const RAM: u32 = 0x84_0000;
const RAM_SIZE: usize = 0x1_0000;
const FLASH_DATA: u32 = 0x80_000C;
const FLASH_CONTROL: u32 = 0x80_000D;
const POWER_RESET: u32 = 0x80_006F;
const ANALOG_ADDRESS: u32 = 0x80_00B8;
const CPU_CONTROL: u32 = 0x80_0602;
/// Code addresses below this times 256 are RAM, the rest is flash.
const RAM_CODE_PAGES: u32 = 0x80_060C;
const SYSTEM_TIMER: u32 = 0x80_0740;
/// Returning here ends [`Chip::call`].
const RETURN: u32 = 0xFFFF_FFF0;

/// Top four bits of a TC32 instruction to those of the Thumb instruction.
const TO_THUMB: [u16; 16] = [
    0x4, 0x5, 0x8, 0x9, 0x7, 0x6, 0xB, 0xA, 0xE, 0xF, 0x2, 0x3, 0xD, 0xC, 0x1, 0x0,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// The CPU restarts from address 0 with the RAM as it is.
    RestartInRam,
    /// The chip restarts from flash.
    Restart,
    PowerCut,
    Returned(u32),
    /// Arrived at [`Chip::stop_at`].
    Reached,
    Watchdog,
    /// Too many instructions.
    Endless,
    /// Ran into something that is no code, or not modelled.
    Fault(String),
}

impl From<PowerCut> for Stop {
    fn from(_: PowerCut) -> Self {
        Self::PowerCut
    }
}

/// What a call to an address does instead of running the code there.
pub type Hook<'a> = &'a dyn Fn(u32) -> Option<u32>;

/// The supply in mV as the ADC sees it on PC5 while that pin is driven high:
/// the lowest and the highest of a burst of samples. Asked once per burst, with
/// the number of flash operations so far.
pub type Supply<'a> = &'a dyn Fn(usize) -> [u32; 2];

/// A supply that is always good.
pub fn good(_: usize) -> [u32; 2] {
    [3_300; 2]
}

pub struct Chip<'a> {
    pub flash: &'a mut Flash,
    pub ram: Vec<u8>,
    pub registers: [u32; 16],
    negative: bool,
    zero: bool,
    carry: bool,
    overflow: bool,
    io: [u8; 0x1000],
    analog: [u8; 0x100],
    ticks: u32,
    command: Vec<u8>,
    data: u8,
    clocks_on_read: bool,
    write_enabled: bool,
    /// An address at which [`Chip::run`] ends.
    pub stop_at: Option<u32>,
    pub supply: Supply<'a>,
    /// Clock ticks since the watchdog was fed.
    unfed: u64,
    /// Every change of a pin register: digital from `0x580`, or analog.
    pub pins: Vec<PinChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinChange {
    pub register: u16,
    pub analog: bool,
    pub from: u8,
    pub to: u8,
}

impl PinChange {
    /// Whether it touches a pin of port `port` (A is 0).
    pub fn touches(&self, port: u8, bit: u8) -> bool {
        let changed = self.from ^ self.to;
        if self.analog {
            // Pulls take two bits a pin; ports B and C have analog enables.
            let pulls = 0x0E + u16::from(port) * 2 + u16::from(bit / 4);
            let enables = [None, Some(0xBD..0xC0), Some(0xC0..0xC3), None];
            self.register == pulls && changed >> (bit % 4 * 2) & 3 != 0
                || enables[usize::from(port)]
                    .as_ref()
                    .is_some_and(|range| range.contains(&self.register))
                    && changed >> bit & 1 != 0
        } else {
            self.register & !7 == 0x580 + u16::from(port) * 8 && changed >> bit & 1 != 0
        }
    }
}

type Step<T> = Result<T, Stop>;

impl<'a> Chip<'a> {
    /// After a real power-up the RAM holds anything; `seed` selects what.
    pub fn new(flash: &'a mut Flash, seed: u32) -> Self {
        // All outputs off, all pins GPIO.
        let mut io = [0; 0x1000];
        for port in 0..5 {
            io[0x582 + 8 * port] = 0xFF;
            io[0x586 + 8 * port] = 0xFF;
        }
        Self {
            flash,
            stop_at: None,
            supply: &good,
            unfed: 0,
            pins: Vec::new(),
            ram: crate::file::dummy_image(RAM_SIZE, seed),
            registers: [0; 16],
            negative: false,
            zero: false,
            carry: false,
            overflow: false,
            io,
            analog: [0; 0x100],
            ticks: 0,
            command: Vec::new(),
            data: 0,
            clocks_on_read: false,
            write_enabled: false,
        }
    }

    /// What the mask ROM does: load the RAM code that the header at address 0
    /// states, and start it.
    pub fn power_up(&mut self) {
        let blocks = u16::from_le_bytes([self.flash.bytes[12], self.flash.bytes[13]]);
        let length = usize::from(blocks) * 16;
        self.ram[..length].copy_from_slice(&self.flash.bytes[..length]);
        self.set_ram_code(length);
        self.registers = [0; 16];
    }

    /// The first `length` bytes of the address space are the RAM.
    pub fn set_ram_code(&mut self, length: usize) {
        self.io[(RAM_CODE_PAGES & 0xFFF) as usize] = length.div_ceil(256) as u8;
    }

    pub fn ram_at(&mut self, address: u32, length: usize) -> &mut [u8] {
        let start = (address - RAM) as usize;
        &mut self.ram[start..start + length]
    }

    /// What the CPU does after [`Stop::RestartInRam`].
    pub fn restart_in_ram(&mut self) {
        self.registers = [0; 16];
        self.unfed = 0;
    }

    pub fn put(&mut self, address: u32, bytes: &[u8]) {
        self.ram_at(address, bytes.len()).copy_from_slice(bytes);
    }

    /// Call a function and run it to its end.
    pub fn call(&mut self, function: u32, arguments: &[u32], hook: Hook) -> Stop {
        self.registers[..arguments.len()].copy_from_slice(arguments);
        self.registers[13] = RAM + 0xF000;
        self.registers[14] = RETURN;
        self.registers[15] = function;
        self.run(20_000_000, hook)
    }

    pub fn run(&mut self, limit: usize, hook: Hook) -> Stop {
        for _ in 0..limit {
            let at = self.registers[15];
            if self.stop_at == Some(at) {
                return Stop::Reached;
            }
            self.unfed += 2;
            if self.unfed > self.watchdog_ticks() {
                return Stop::Watchdog;
            }
            if at == RETURN {
                return Stop::Returned(self.registers[0]);
            }
            if let Some(result) = hook(at) {
                self.registers[0] = result;
                self.registers[15] = self.registers[14] & !1;
                continue;
            }
            if let Err(stop) = self.step(at) {
                return match stop {
                    Stop::Fault(what) => Stop::Fault(format!("{at:#x}: {what}")),
                    stop => stop,
                };
            }
        }
        Stop::Endless
    }

    /// The time the watchdog allows, without end while it is off.
    fn watchdog_ticks(&self) -> u64 {
        let control = u32::from_le_bytes([0x620, 0x621, 0x622, 0x623].map(|at| self.io[at]));
        if control & 1 << 23 == 0 {
            return u64::MAX;
        }
        u64::from(control >> 9 & 0x3FFF) << 18
    }

    /// The ADC writes to the RAM: the supply if PC5 is driven high, else zero.
    fn sample(&mut self) {
        let driven = self.io[0x592] & 0x20 == 0 && self.io[0x593] & 0x20 != 0;
        let supply = if driven {
            (self.supply)(self.flash.ops.len())
        } else {
            [0; 2]
        };
        let start = usize::from(u16::from_le_bytes([self.io[0xB08], self.io[0xB09]]));
        let words = (usize::from(self.io[0xB0A]) + 1) * 4;
        let burst = self.ram[start..start + 4 * words].as_chunks_mut::<4>().0;
        for (word, millivolt) in burst.iter_mut().zip(supply.into_iter().cycle()) {
            *word = ((millivolt << 13) / (8 * 1_175)).to_le_bytes();
        }
    }

    fn clock_flash(&mut self) {
        let shown = self.command.len();
        self.data = match self.command[..] {
            [0x05, ..] => self.flash.status,
            [0x03, a, b, c, ..] => {
                let start = u32::from_be_bytes([0, a, b, c]);
                self.flash.bytes[self.flash.index(start + shown as u32 - 4)]
            }
            [0x9F, ..] => self.flash.jedec_id()[(shown - 1) % 3],
            _ => 0,
        };
        self.command.push(0);
    }

    fn end_flash_command(&mut self) -> Step<()> {
        self.clocks_on_read = false;
        let command = core::mem::take(&mut self.command);
        let enabled = self.write_enabled;
        self.write_enabled = command[..] == [0x06];
        let address = |bytes: &[u8]| u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        match command[..] {
            [0x01 | 0x02 | 0x20, ..] if !enabled => {
                return Err(Stop::Fault("flash write without enable".into()));
            }
            [0x01, value, ..] => self.flash.write_status(value)?,
            [0x20, _, _, _] => self.flash.erase(address(&command[1..]))?,
            [0x02, _, _, _, ..] => self.flash.program(address(&command[1..]), &command[4..])?,
            _ => {}
        }
        Ok(())
    }

    fn ram_code_end(&self) -> usize {
        usize::from(self.io[(RAM_CODE_PAGES & 0xFFF) as usize]) * 256
    }

    fn fetch(&self, address: u32) -> Step<u16> {
        let at = address as usize;
        let memory = if at < self.ram_code_end() {
            &self.ram
        } else {
            &self.flash.bytes
        };
        match memory.get(at..at + 2) {
            Some(bytes) => Ok(u16::from_le_bytes([bytes[0], bytes[1]])),
            None => Err(Stop::Fault("no code here".into())),
        }
    }

    fn read_byte(&mut self, address: u32) -> Step<u8> {
        Ok(match address {
            0..0x80_0000 if (address as usize) < self.ram_code_end() => self.ram[address as usize],
            0..0x10_0000 => self.flash.bytes[self.flash.index(address)],
            FLASH_DATA => {
                let data = self.data;
                if self.clocks_on_read {
                    self.clock_flash();
                }
                data
            }
            // Never busy.
            FLASH_CONTROL => 0,
            SYSTEM_TIMER => {
                self.ticks = self.ticks.wrapping_add(0x100);
                self.ticks as u8
            }
            // Timer 0, coarser: it only times waits.
            0x80_0630 => {
                self.ticks = self.ticks.wrapping_add(0x4000);
                self.unfed += 0x4000;
                self.ticks as u8
            }
            0x80_0631..0x80_0634 => (self.ticks >> (8 * (address & 3))) as u8,
            0x80_0741..0x80_0744 => (self.ticks >> (8 * (address & 3))) as u8,
            0x80_00BA => 0,
            0x80_0000..0x80_1000 => self.io[(address & 0xFFF) as usize],
            RAM..0x85_0000 => self.ram[(address - RAM) as usize],
            _ => return Err(Stop::Fault(format!("reads {address:#x}"))),
        })
    }

    fn write_byte(&mut self, address: u32, value: u8) -> Step<()> {
        match address {
            FLASH_DATA => match self.command[..] {
                [0x03, _, _, _, ..] | [0x05 | 0x9F, ..] => self.clock_flash(),
                _ => self.command.push(value),
            },
            FLASH_CONTROL => match value {
                0 => self.command.clear(),
                1 => self.end_flash_command()?,
                _ => self.clocks_on_read = true,
            },
            CPU_CONTROL if value & 0x80 != 0 => return Err(Stop::RestartInRam),
            POWER_RESET if value & 0x20 != 0 => return Err(Stop::Restart),
            // Status bits, cleared by writing them. Bit 3 feeds the watchdog.
            0x80_0623 => {
                if value & 8 != 0 {
                    self.unfed = 0;
                }
            }
            0x80_0000..0x80_1000 => {
                let at = (address & 0xFFF) as usize;
                let from = core::mem::replace(&mut self.io[at], value);
                if (0x580..0x5A8).contains(&at) && from != value {
                    self.pins.push(PinChange {
                        register: at as u16,
                        analog: false,
                        from,
                        to: value,
                    });
                }
                if at == 0xB10 && value & 4 != 0 {
                    self.sample();
                }
                if address == ANALOG_ADDRESS + 2 {
                    self.access_analog(value & 0x20 != 0);
                }
            }
            RAM..0x85_0000 => self.ram[(address - RAM) as usize] = value,
            // The stock bootloader writes its register table with the register
            // base added twice. What the chip makes of that is not documented;
            // nothing here depends on it.
            0x100_0000..0x100_1000 => {}
            _ => return Err(Stop::Fault(format!("writes {address:#x}"))),
        }
        Ok(())
    }

    fn access_analog(&mut self, write: bool) {
        let register = self.io[(ANALOG_ADDRESS & 0xFFF) as usize];
        let data = &mut self.io[(ANALOG_ADDRESS & 0xFFF) as usize + 1];
        let cell = &mut self.analog[usize::from(register)];
        if !write {
            *data = *cell;
        } else if *cell != *data {
            if matches!(register, 0x0E..=0x15 | 0xBD..=0xC2) {
                self.pins.push(PinChange {
                    register: register.into(),
                    analog: true,
                    from: *cell,
                    to: *data,
                });
            }
            *cell = *data;
        }
    }

    fn load(&mut self, address: u32, size: u32) -> Step<u32> {
        if (RAM..0x85_0000 - 3).contains(&address) {
            let at = (address - RAM) as usize;
            let word = u32::from_le_bytes([0, 1, 2, 3].map(|index| self.ram[at + index]));
            return Ok(word & u32::MAX >> (32 - 8 * size));
        }
        let mut value = 0;
        for index in 0..size {
            value |= u32::from(self.read_byte(address.wrapping_add(index))?) << (8 * index);
        }
        Ok(value)
    }

    fn save(&mut self, address: u32, size: u32, value: u32) -> Step<()> {
        for index in 0..size {
            self.write_byte(address.wrapping_add(index), (value >> (8 * index)) as u8)?;
        }
        Ok(())
    }

    fn flags(&mut self, value: u32) -> u32 {
        self.negative = value >> 31 != 0;
        self.zero = value == 0;
        value
    }

    fn add(&mut self, a: u32, b: u32, carry: bool) -> u32 {
        let wide = u64::from(a) + u64::from(b) + u64::from(carry);
        let value = wide as u32;
        self.carry = wide > u64::from(u32::MAX);
        self.overflow = (a ^ value) & (b ^ value) & 1 << 31 != 0;
        self.flags(value)
    }

    fn subtract(&mut self, a: u32, b: u32) -> u32 {
        self.add(a, !b, true)
    }

    fn shift(&mut self, kind: u16, value: u32, by: u32) -> u32 {
        let result = match kind {
            0 => value.checked_shl(by).unwrap_or(0),
            1 => value.checked_shr(by).unwrap_or(0),
            _ => ((value as i32) >> by.min(31)) as u32,
        };
        if by != 0 {
            self.carry = match kind {
                0 => by <= 32 && value.checked_shr(32 - by).unwrap_or(0) & 1 != 0,
                _ => by <= 32 && ((value as i32) >> (by - 1).min(31)) as u32 & 1 != 0,
            };
        }
        self.flags(result)
    }

    fn holds(&self, condition: u16) -> bool {
        let base = match condition >> 1 {
            0 => self.zero,
            1 => self.carry,
            2 => self.negative,
            3 => self.overflow,
            4 => self.carry && !self.zero,
            5 => self.negative == self.overflow,
            6 => !self.zero && self.negative == self.overflow,
            _ => true,
        };
        base != (condition & 1 != 0)
    }

    #[allow(clippy::too_many_lines)]
    fn step(&mut self, at: u32) -> Step<()> {
        let raw = self.fetch(at)?;
        let op = raw & 0xFFF | TO_THUMB[usize::from(raw >> 12)] << 12;
        let next = at.wrapping_add(2);
        self.registers[15] = next;
        let low = |shift: u16| usize::from(op >> shift & 7);
        let (rd, rn, rm) = (low(0), low(3), low(6));
        let imm5 = u32::from(op >> 6 & 31);
        let imm8 = u32::from(op & 0xFF);
        match op >> 12 {
            0x0 | 0x1 if op >> 11 != 3 => {
                let kind = op >> 11;
                let by = if imm5 == 0 && kind != 0 { 32 } else { imm5 };
                self.registers[rd] = self.shift(kind, self.registers[rn], by);
            }
            0x1 => {
                let b = if op & 0x400 != 0 {
                    rm as u32
                } else {
                    self.registers[rm]
                };
                let a = self.registers[rn];
                self.registers[rd] = if op & 0x200 != 0 {
                    self.subtract(a, b)
                } else {
                    self.add(a, b, false)
                };
            }
            0x2 | 0x3 => {
                let register = low(8);
                let a = self.registers[register];
                match op >> 11 & 3 {
                    0 => self.registers[register] = self.flags(imm8),
                    1 => _ = self.subtract(a, imm8),
                    2 => self.registers[register] = self.add(a, imm8, false),
                    _ => self.registers[register] = self.subtract(a, imm8),
                }
            }
            0x4 if op & 0x800 != 0 => {
                let address = ((at + 4) & !3) + imm8 * 4;
                self.registers[low(8)] = self.load(address, 4)?;
            }
            0x4 if op & 0x400 != 0 => {
                let target = usize::from(op & 7 | op >> 4 & 8);
                let source = self.registers[usize::from(op >> 3 & 15)];
                match op >> 8 & 3 {
                    0 => {
                        self.registers[target] = self.registers[target].wrapping_add(source);
                    }
                    1 => _ = self.subtract(self.registers[target], source),
                    2 if target == 15 => self.registers[15] = source & !1,
                    2 => self.registers[target] = source,
                    _ => self.registers[15] = source & !1,
                }
            }
            0x4 => {
                let (a, b) = (self.registers[rd], self.registers[rn]);
                let result = match op >> 6 & 15 {
                    0x0 => self.flags(a & b),
                    0x1 => self.flags(a ^ b),
                    0x2 => self.shift(0, a, b & 0xFF),
                    0x3 => self.shift(1, a, b & 0xFF),
                    0x4 => self.shift(2, a, b & 0xFF),
                    0x5 => self.add(a, b, self.carry),
                    0x6 => self.add(a, !b, self.carry),
                    0x7 => {
                        let turned = a.rotate_right(b & 31);
                        if b & 0xFF != 0 {
                            self.carry = turned >> 31 != 0;
                        }
                        self.flags(turned)
                    }
                    0x8 => {
                        self.flags(a & b);
                        a
                    }
                    0x9 => self.subtract(0, b),
                    0xA => {
                        self.subtract(a, b);
                        a
                    }
                    0xC => self.flags(a | b),
                    0xD => self.flags(a.wrapping_mul(b)),
                    0xE => self.flags(a & !b),
                    0xF => self.flags(!b),
                    _ => return Err(Stop::Fault(format!("instruction {raw:04x}"))),
                };
                self.registers[rd] = result;
            }
            0x5 => {
                let address = self.registers[rn].wrapping_add(self.registers[rm]);
                let value = self.registers[rd];
                match op >> 9 & 7 {
                    0 => self.save(address, 4, value)?,
                    1 => self.save(address, 2, value)?,
                    2 => self.save(address, 1, value)?,
                    3 => self.registers[rd] = self.load(address, 1)? as i8 as u32,
                    4 => self.registers[rd] = self.load(address, 4)?,
                    5 => self.registers[rd] = self.load(address, 2)?,
                    6 => self.registers[rd] = self.load(address, 1)?,
                    _ => self.registers[rd] = self.load(address, 2)? as i16 as u32,
                }
            }
            0x6..=0x9 => {
                let (size, register, address) = match op >> 12 {
                    0x6 => (4, rd, self.registers[rn].wrapping_add(imm5 * 4)),
                    0x7 => (1, rd, self.registers[rn].wrapping_add(imm5)),
                    0x8 => (2, rd, self.registers[rn].wrapping_add(imm5 * 2)),
                    _ => (4, low(8), self.registers[13].wrapping_add(imm8 * 4)),
                };
                if op & 0x800 != 0 {
                    self.registers[register] = self.load(address, size)?;
                } else {
                    self.save(address, size, self.registers[register])?;
                }
            }
            0xA => {
                let base = if op & 0x800 != 0 {
                    self.registers[13]
                } else {
                    (at + 4) & !3
                };
                self.registers[low(8)] = base.wrapping_add(imm8 * 4);
            }
            0xB => self.stack(raw, op, imm8)?,
            0xC => {
                let base = low(8);
                for register in (0..8).filter(|bit| op & 1 << bit != 0) {
                    let address = self.registers[base];
                    if op & 0x800 != 0 {
                        self.registers[register] = self.load(address, 4)?;
                    } else {
                        self.save(address, 4, self.registers[register])?;
                    }
                    self.registers[base] = address.wrapping_add(4);
                }
            }
            0xD => {
                if self.holds(op >> 8 & 15) {
                    self.registers[15] = next.wrapping_add(2 + (imm8 as i8 as u32) * 2);
                }
            }
            0xE => {
                let offset = (i32::from(op << 5) << 16 >> 20) as u32;
                self.registers[15] = next.wrapping_add(2).wrapping_add(offset);
            }
            _ => {
                let second = u32::from(self.fetch(next)?);
                let high = (u32::from(op & 0x7FF) << 21) as i32 >> 9;
                let target = (at + 4)
                    .wrapping_add(high as u32)
                    .wrapping_add((second & 0x7FF) * 2);
                self.registers[14] = next.wrapping_add(2) | 1;
                self.registers[15] = target;
            }
        }
        Ok(())
    }

    /// Stack pointer, push and pop, and TC32's status register moves.
    fn stack(&mut self, raw: u16, op: u16, imm8: u32) -> Step<()> {
        match op >> 8 & 15 {
            0x0 => {
                let offset = (imm8 & 0x7F) * 4;
                let sp = self.registers[13];
                self.registers[13] = if imm8 & 0x80 != 0 {
                    sp.wrapping_sub(offset)
                } else {
                    sp.wrapping_add(offset)
                };
            }
            kind @ (0x4 | 0x5 | 0xC | 0xD) => {
                let mut list: Vec<usize> = (0..8).filter(|bit| op & 1 << bit != 0).collect();
                let pops = kind & 8 != 0;
                if kind & 1 != 0 {
                    list.push(if pops { 15 } else { 14 });
                }
                if !pops {
                    self.registers[13] = self.registers[13].wrapping_sub(4 * list.len() as u32);
                }
                let mut address = self.registers[13];
                for register in list {
                    if pops {
                        let value = self.load(address, 4)?;
                        self.registers[register] = if register == 15 { value & !1 } else { value };
                        self.registers[13] = address.wrapping_add(4);
                    } else {
                        self.save(address, 4, self.registers[register])?;
                    }
                    address = address.wrapping_add(4);
                }
            }
            // The processor mode: only one stack is modelled.
            0xB => {}
            _ => return Err(Stop::Fault(format!("instruction {raw:04x}"))),
        }
        Ok(())
    }
}
