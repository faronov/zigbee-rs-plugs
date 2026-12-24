//! The flash of the plug: 1 MiB.

use std::ops::Range;

pub const SIZE: usize = 0x10_0000;
pub const SECTOR: usize = 0x1000;
pub const PAGE: usize = 0x100;

pub const GIGADEVICE: [u8; 2] = [0xC8, 0x60];
/// The HAL treats this one differently: no write without a supply guard.
pub const ZBIT: [u8; 2] = [0x5E, 0x32];
pub const PUYA: [u8; 2] = [0x85, 0x60];

/// What no image of ours may ever change: the Tuya bootloader, and everything
/// from the stock network records up, except the bootloader's marker.
pub const PROTECTED: [Range<u32>; 3] = [0..0x8000, 0xD_8000..0xF_7000, 0xF_8000..0x10_0000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Erase(u32),
    Program(u32, usize),
    /// The status register, which holds the write lock.
    Status(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerCut;

/// How a cut leaves the operation it hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Torn {
    NotStarted,
    /// The first half of the bytes are done.
    Half,
    /// An erase first writes everything to zero, and got through the first half
    /// of that. Seen on a real module. For a write the same as `Half`.
    Zeroed,
    /// Any of the bits that were to change have changed. The number selects
    /// which. In an erase, an odd number starts from a sector of zeros.
    Random(u32),
    /// For a write of at most 12 bytes: exactly this is there afterwards.
    Reads([u8; 12]),
}

/// What a write lock that is neither off nor complete protects. This differs
/// between makers, and an interrupted status write can leave any of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartLock {
    All,
    /// 64 KiB at the end, or 2, 4, 8 times that.
    End,
    /// The same at the start.
    Start,
}

impl Torn {
    /// Bits of byte `index`, of `length`, that got as far as changing.
    fn done(self, index: usize, length: usize) -> u8 {
        match self {
            Self::NotStarted | Self::Reads(_) => 0,
            Self::Half | Self::Zeroed if index < length / 2 => 0xFF,
            Self::Half | Self::Zeroed => 0,
            Self::Random(seed) => {
                let mixed = (seed ^ index as u32).wrapping_mul(0x9E37_79B1);
                ((mixed ^ mixed >> 15).wrapping_mul(0x85EB_CA77) >> 13) as u8
            }
        }
    }

    /// What an interrupted erase makes of byte `index`.
    fn erased(self, old: u8, index: usize) -> u8 {
        let done = self.done(index, SECTOR);
        match self {
            Self::Zeroed => old & !done,
            Self::Random(seed) if seed % 2 == 1 => done,
            _ => old | done,
        }
    }
}

#[derive(Clone)]
pub struct Flash {
    pub bytes: Vec<u8>,
    /// Bits 2 to 4 lock the chip: 7 all of it, 6 everything below `0xC0000`.
    pub status: u8,
    pub ops: Vec<Op>,
    /// Operations left before the power fails.
    pub cut: Option<(usize, Torn)>,
    /// What each operation left behind, if asked for: address and bytes of its
    /// sector or page.
    pub history: Option<Vec<(usize, Vec<u8>)>>,
    /// First two bytes of the JEDEC ID: the maker, which differs from plug to
    /// plug. Only the ID; the behaviour here is the same for all of them.
    pub maker: [u8; 2],
    /// The third byte: the size, as a power of two.
    pub capacity: u8,
    pub part_lock: PartLock,
    /// Status writes that are ignored before one works.
    pub refused: usize,
    /// A page that ignores this many writes.
    pub failing: Option<(usize, usize)>,
}

impl Flash {
    pub fn new(bytes: Vec<u8>) -> Self {
        assert_eq!(bytes.len(), SIZE);
        Self {
            bytes,
            status: 0,
            ops: Vec::new(),
            cut: None,
            history: None,
            maker: GIGADEVICE,
            capacity: SIZE.ilog2() as u8,
            part_lock: PartLock::All,
            refused: 0,
            failing: None,
        }
    }

    fn record(&mut self, start: usize, length: usize) {
        if let Some(history) = &mut self.history {
            history.push((start, self.bytes[start..start + length].to_vec()));
        }
    }

    /// The chip ignores address bits it does not have.
    pub fn index(&self, address: u32) -> usize {
        address as usize % self.bytes.len()
    }

    pub fn jedec_id(&self) -> [u8; 3] {
        [self.maker[0], self.maker[1], self.capacity]
    }

    fn locked(&self, address: usize) -> bool {
        match self.status >> 2 & 7 {
            0 => false,
            6 => address < 0xC_0000,
            7 => true,
            part => {
                let length = (0x1_0000 << (part - 1)).min(SIZE);
                match self.part_lock {
                    PartLock::All => true,
                    PartLock::End => address >= SIZE - length,
                    PartLock::Start => address < length,
                }
            }
        }
    }

    /// How far this operation gets, if the power fails in it.
    fn step(&mut self, op: Op) -> Result<Option<Torn>, PowerCut> {
        match &mut self.cut {
            Some((0, Torn::NotStarted)) => return Err(PowerCut),
            Some((0, torn)) => {
                let torn = *torn;
                self.ops.push(op);
                return Ok(Some(torn));
            }
            Some((left, _)) => *left -= 1,
            None => {}
        }
        self.ops.push(op);
        Ok(None)
    }

    fn end(torn: Option<Torn>) -> Result<(), PowerCut> {
        torn.map_or(Ok(()), |_| Err(PowerCut))
    }

    /// Erase the sector that holds `address`. A locked chip ignores it.
    pub fn erase(&mut self, address: u32) -> Result<(), PowerCut> {
        let start = self.index(address) & !(SECTOR - 1);
        let torn = self.step(Op::Erase(start as u32))?;
        if !self.locked(start) {
            for (index, byte) in self.bytes[start..start + SECTOR].iter_mut().enumerate() {
                *byte = torn.map_or(0xFF, |torn| torn.erased(*byte, index));
            }
        }
        self.record(start, SECTOR);
        Self::end(torn)
    }

    /// Program bytes. The address wraps inside its page, as in the chip.
    pub fn program(&mut self, address: u32, data: &[u8]) -> Result<(), PowerCut> {
        let start = self.index(address);
        let torn = self.step(Op::Program(start as u32, data.len()))?;
        let fails = match &mut self.failing {
            Some((page, times)) if *page == start & !(PAGE - 1) && *times > 0 => {
                *times -= 1;
                true
            }
            _ => false,
        };
        if !self.locked(start) && !fails {
            for (index, value) in data.iter().enumerate() {
                let at = (start & !(PAGE - 1)) | ((start + index) % PAGE);
                let done = torn.map_or(0xFF, |torn| torn.done(index, data.len()));
                self.bytes[at] &= match torn {
                    Some(Torn::Reads(bytes)) => bytes[index],
                    _ => value | !done,
                };
            }
        }
        self.record(start & !(PAGE - 1), PAGE);
        Self::end(torn)
    }

    pub fn write_status(&mut self, value: u8) -> Result<(), PowerCut> {
        let torn = self.step(Op::Status(value))?;
        if self.refused > 0 {
            self.refused -= 1;
        } else {
            // Its bits are cells like any other: some may have got through.
            let done = match torn {
                None => 0xFF,
                Some(Torn::Half) => 0x0F,
                Some(torn) => torn.done(0, 2),
            };
            self.status = match torn {
                Some(Torn::Zeroed) => 0,
                _ => self.status & !done | value & done,
            };
        }
        self.record(0, 0);
        Self::end(torn)
    }

    /// Erases and programs in a [`PROTECTED`] range, since `ops` was cleared.
    pub fn violations(&self) -> usize {
        let touches = |op: &Op| match *op {
            Op::Erase(at) | Op::Program(at, _) => PROTECTED.iter().any(|range| range.contains(&at)),
            Op::Status(_) => false,
        };
        self.ops.iter().filter(|op| touches(op)).count()
    }
}
