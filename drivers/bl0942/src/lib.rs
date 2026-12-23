//! BL0942 UART protocol and fixed-point measurement conversion.
//!
//! The transport is deliberately abstract: firmware writes command arrays and
//! feeds received bytes into [`StreamParser`], or lets [`Link`] run the
//! request/response exchange and judge each frame with [`Plausibility`].
//!
//! The receive path avoids division, so it can run in an interrupt of a core
//! without a divider.

#![no_std]

mod link;
mod plausibility;

pub use link::{
    Link, LinkEvent, Port, PortError, REQUEST_INTERVAL_MS, RESPONSE_DEADLINE_MS, Reading,
};
pub use plausibility::{FROZEN_FRAMES, Implausible, Plausibility};

pub const READ_COMMAND: u8 = 0x58;
pub const WRITE_COMMAND: u8 = 0xA8;
pub const FULL_PACKET_REGISTER: u8 = 0xAA;
pub const PACKET_HEADER: u8 = 0x55;
pub const FRAME_LEN: usize = 23;
pub const COUNTER_MODULUS: u32 = 1 << 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    InvalidAddress,
    /// A calibration factor is zero or outside the fixed-point range.
    InvalidReference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    BadHeader,
    BadChecksum { expected: u8, actual: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawFrame {
    pub current_rms: u32,
    pub voltage_rms: u32,
    pub current_fast_rms: u32,
    pub active_power: i32,
    pub energy_counter: u32,
    pub frequency_period: u16,
    pub status: u8,
}

impl RawFrame {
    pub fn parse(bytes: &[u8; FRAME_LEN], address: u8) -> Result<Self, ParseError> {
        if bytes[0] != PACKET_HEADER {
            return Err(ParseError::BadHeader);
        }
        let expected = frame_checksum(address, &bytes[..FRAME_LEN - 1]);
        let actual = bytes[FRAME_LEN - 1];
        if expected != actual {
            return Err(ParseError::BadChecksum { expected, actual });
        }

        Ok(Self {
            current_rms: read_u24(&bytes[1..4]),
            voltage_rms: read_u24(&bytes[4..7]),
            current_fast_rms: read_u24(&bytes[7..10]),
            active_power: read_i24(&bytes[10..13]),
            energy_counter: read_u24(&bytes[13..16]),
            frequency_period: u16::from_le_bytes([bytes[16], bytes[17]]),
            status: bytes[19],
        })
    }

    /// Mains frequency, `None` while the chip measures none.
    pub const fn frequency_millihz(&self) -> Option<u32> {
        match self.frequency_period {
            0 => None,
            period => Some(1_000_000_000 / period as u32),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Calibration {
    voltage_scale: Scale,
    current_scale: Scale,
    power_scale: Scale,
    energy_counts_per_kwh: u32,
}

impl Calibration {
    pub const fn new(
        voltage_counts_per_volt: u32,
        current_counts_per_amp: u32,
        power_counts_per_watt: u32,
        energy_counts_per_kwh: u32,
    ) -> Result<Self, ConfigError> {
        let (Some(voltage_scale), Some(current_scale), Some(power_scale)) = (
            Scale::new(voltage_counts_per_volt),
            Scale::new(current_counts_per_amp),
            Scale::new(power_counts_per_watt),
        ) else {
            return Err(ConfigError::InvalidReference);
        };
        if energy_counts_per_kwh == 0 {
            return Err(ConfigError::InvalidReference);
        }
        Ok(Self {
            voltage_scale,
            current_scale,
            power_scale,
            energy_counts_per_kwh,
        })
    }

    /// Reference values for a common 1 mOhm shunt and 5x390 kOhm/510 Ohm
    /// voltage divider. Production devices should be calibrated individually.
    pub const fn common_reference_board() -> Self {
        match Self::new(15_883, 251_066, 623, 5_347) {
            Ok(calibration) => calibration,
            Err(_) => panic!("reference calibration is valid"),
        }
    }

    pub const fn energy_counts_per_kwh(&self) -> u32 {
        self.energy_counts_per_kwh
    }
}

/// The values protection needs, in engineering units.
///
/// The frequency is [`RawFrame::frequency_millihz`]; energy is accumulated by
/// [`EnergyTracker`] because the chip's 24-bit counter wraps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measurement {
    pub voltage_mv: u32,
    pub current_ma: u32,
    pub active_power_mw: i32,
}

impl Measurement {
    pub const fn from_raw(frame: RawFrame, calibration: Calibration) -> Self {
        let power = calibration
            .power_scale
            .apply(frame.active_power.unsigned_abs()) as i32;
        Self {
            voltage_mv: calibration.voltage_scale.apply(frame.voltage_rms),
            current_ma: calibration.current_scale.apply(frame.current_rms),
            active_power_mw: if frame.active_power < 0 {
                -power
            } else {
                power
            },
        }
    }
}

/// Conversion of a 24-bit register to thousandths of its unit, as a
/// multiplication and a shift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Scale {
    multiplier: u32,
}

impl Scale {
    const SHIFT: u32 = 24;

    /// `None` for a zero divisor or a factor outside the fixed-point range.
    const fn new(counts_per_unit: u32) -> Option<Self> {
        if counts_per_unit == 0 {
            return None;
        }
        let divisor = counts_per_unit as u64;
        // Rounded up, so exact multiples convert exactly.
        let multiplier = (1_000u64 << Self::SHIFT).div_ceil(divisor);
        if multiplier > i32::MAX as u64 {
            return None;
        }
        Some(Self {
            multiplier: multiplier as u32,
        })
    }

    const fn apply(self, register: u32) -> u32 {
        let register = register & (COUNTER_MODULUS - 1);
        ((register as u64 * self.multiplier as u64) >> Self::SHIFT) as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedResult {
    Pending,
    Frame(RawFrame),
    Error(ParseError),
}

pub struct StreamParser {
    address: u8,
    buffer: [u8; FRAME_LEN],
    len: usize,
}

impl StreamParser {
    pub fn new(address: u8) -> Result<Self, ConfigError> {
        validate_address(address)?;
        Ok(Self {
            address,
            buffer: [0; FRAME_LEN],
            len: 0,
        })
    }

    pub fn push(&mut self, byte: u8) -> FeedResult {
        if self.len == 0 {
            if byte == PACKET_HEADER {
                self.buffer[0] = byte;
                self.len = 1;
            }
            return FeedResult::Pending;
        }

        self.buffer[self.len] = byte;
        self.len += 1;
        if self.len != FRAME_LEN {
            return FeedResult::Pending;
        }

        let frame = self.buffer;
        match RawFrame::parse(&frame, self.address) {
            Ok(frame) => {
                self.len = 0;
                FeedResult::Frame(frame)
            }
            Err(error) => {
                self.resynchronize();
                FeedResult::Error(error)
            }
        }
    }

    pub const fn buffered_len(&self) -> usize {
        self.len
    }

    /// Forget a partial frame.
    pub const fn clear(&mut self) {
        self.len = 0;
    }

    fn resynchronize(&mut self) {
        let next_header = self.buffer[1..]
            .iter()
            .position(|byte| *byte == PACKET_HEADER)
            .map(|offset| offset + 1);
        if let Some(start) = next_header {
            let remaining = FRAME_LEN - start;
            self.buffer.copy_within(start..FRAME_LEN, 0);
            self.len = remaining;
        } else {
            self.len = 0;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterEvent {
    First,
    Advanced(u32),
    Wrapped(u32),
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnergyTracker {
    previous: Option<u32>,
    energy_counts_per_kwh: u32,
    remainder: u64,
    total_uwh: u64,
}

impl EnergyTracker {
    pub const fn new(energy_counts_per_kwh: u32) -> Result<Self, ConfigError> {
        if energy_counts_per_kwh == 0 {
            return Err(ConfigError::InvalidReference);
        }
        Ok(Self {
            previous: None,
            energy_counts_per_kwh,
            remainder: 0,
            total_uwh: 0,
        })
    }

    pub fn observe(&mut self, counter: u32) -> CounterEvent {
        let counter = counter & (COUNTER_MODULUS - 1);
        let Some(previous) = self.previous.replace(counter) else {
            return CounterEvent::First;
        };

        if counter >= previous {
            let delta = counter - previous;
            self.add_counts(delta);
            return CounterEvent::Advanced(delta);
        }

        if previous >= 0xF0_0000 && counter <= 0x0F_FFFF {
            let delta = COUNTER_MODULUS - previous + counter;
            self.add_counts(delta);
            CounterEvent::Wrapped(delta)
        } else {
            CounterEvent::Reset
        }
    }

    pub const fn total_uwh(&self) -> u64 {
        self.total_uwh
    }

    /// Restore the durable lifetime total and re-baseline the hardware
    /// counter on the next sample.
    pub fn restore_total_uwh(&mut self, total_uwh: u64) {
        self.previous = None;
        self.remainder = 0;
        self.total_uwh = total_uwh;
    }

    fn add_counts(&mut self, counts: u32) {
        // 24 bits of counts times 1e9 stay below 2^54.
        let numerator = self.remainder + u64::from(counts) * 1_000_000_000;
        let divisor = u64::from(self.energy_counts_per_kwh);
        self.remainder = numerator % divisor;
        self.total_uwh = self.total_uwh.saturating_add(numerator / divisor);
    }
}

pub fn full_packet_request(address: u8) -> Result<[u8; 2], ConfigError> {
    validate_address(address)?;
    Ok([READ_COMMAND | address, FULL_PACKET_REGISTER])
}

pub fn read_register_request(address: u8, register: u8) -> Result<[u8; 2], ConfigError> {
    validate_address(address)?;
    Ok([READ_COMMAND | address, register])
}

pub fn write_register_request(
    address: u8,
    register: u8,
    value: u32,
) -> Result<[u8; 6], ConfigError> {
    validate_address(address)?;
    let mut packet = [
        WRITE_COMMAND | address,
        register,
        value as u8,
        (value >> 8) as u8,
        (value >> 16) as u8,
        0,
    ];
    packet[5] = checksum(&packet[..5]);
    Ok(packet)
}

pub fn frame_checksum(address: u8, bytes_without_checksum: &[u8]) -> u8 {
    let seed = READ_COMMAND | address;
    bytes_without_checksum
        .iter()
        .fold(seed, |sum, byte| sum.wrapping_add(*byte))
        ^ 0xFF
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) ^ 0xFF
}

const fn validate_address(address: u8) -> Result<(), ConfigError> {
    if address <= 3 {
        Ok(())
    } else {
        Err(ConfigError::InvalidAddress)
    }
}

fn read_u24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

fn read_i24(bytes: &[u8]) -> i32 {
    let value = read_u24(bytes);
    if value & 0x80_0000 != 0 {
        (value | 0xFF00_0000) as i32
    } else {
        value as i32
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The wire form of `frame`.
    pub(crate) fn encode(address: u8, frame: RawFrame) -> [u8; FRAME_LEN] {
        let mut bytes = [0u8; FRAME_LEN];
        bytes[0] = PACKET_HEADER;
        write_u24(&mut bytes[1..4], frame.current_rms);
        write_u24(&mut bytes[4..7], frame.voltage_rms);
        write_u24(&mut bytes[7..10], frame.current_fast_rms);
        write_u24(&mut bytes[10..13], frame.active_power as u32);
        write_u24(&mut bytes[13..16], frame.energy_counter);
        bytes[16..18].copy_from_slice(&frame.frequency_period.to_le_bytes());
        bytes[19] = frame.status;
        bytes[22] = frame_checksum(address, &bytes[..22]);
        bytes
    }

    fn write_u24(bytes: &mut [u8], value: u32) {
        bytes[0] = value as u8;
        bytes[1] = (value >> 8) as u8;
        bytes[2] = (value >> 16) as u8;
    }

    fn sample_frame(address: u8) -> [u8; FRAME_LEN] {
        encode(
            address,
            RawFrame {
                current_rms: 251_066,
                voltage_rms: 15_883 * 230,
                current_fast_rms: 0,
                active_power: 623 * 100,
                energy_counter: 5_347,
                frequency_period: 20_000,
                status: 0x02,
            },
        )
    }

    #[test]
    fn parses_and_scales_full_packet() {
        let raw = RawFrame::parse(&sample_frame(0), 0).unwrap();
        let reading = Measurement::from_raw(raw, Calibration::common_reference_board());
        assert_eq!(reading.voltage_mv, 230_000);
        assert_eq!(reading.current_ma, 1_000);
        assert_eq!(reading.active_power_mw, 100_000);
        assert_eq!(raw.frequency_millihz(), Some(50_000));
        assert_eq!(raw.energy_counter, 5_347);
        assert_eq!(raw.status, 0x02);
    }

    /// The multiply-shift conversion stays within one unit of the exact
    /// quotient over the whole register range, and never below it.
    #[test]
    fn scaling_matches_the_exact_quotient() {
        for counts in [623u32, 15_883, 251_066] {
            let scale = Scale::new(counts).unwrap();
            for register in (0..COUNTER_MODULUS)
                .step_by(9_973)
                .chain([COUNTER_MODULUS - 1])
            {
                let exact = (u64::from(register) * 1_000 / u64::from(counts)) as u32;
                let scaled = scale.apply(register);
                assert!(
                    scaled == exact || scaled == exact + 1,
                    "{register} / {counts}"
                );
            }
        }
        assert_eq!(Scale::new(0), None);
        assert_eq!(Scale::new(1), None);
        assert_eq!(
            Calibration::new(1_000, 1_000, 1_000, 0),
            Err(ConfigError::InvalidReference)
        );
    }

    #[test]
    fn signed_24_bit_power_is_preserved() {
        let mut bytes = sample_frame(0);
        write_u24(&mut bytes[10..13], 0xFF_FFFF);
        bytes[22] = frame_checksum(0, &bytes[..22]);
        assert_eq!(RawFrame::parse(&bytes, 0).unwrap().active_power, -1);
    }

    #[test]
    fn stream_parser_ignores_noise_and_emits_frame() {
        let mut parser = StreamParser::new(0).unwrap();
        assert_eq!(parser.push(0x12), FeedResult::Pending);
        let frame = sample_frame(0);
        let mut result = FeedResult::Pending;
        for byte in frame {
            result = parser.push(byte);
        }
        assert!(matches!(result, FeedResult::Frame(_)));
        assert_eq!(parser.buffered_len(), 0);
    }

    #[test]
    fn checksum_failure_is_reported() {
        let mut frame = sample_frame(0);
        frame[5] ^= 1;
        assert!(matches!(
            RawFrame::parse(&frame, 0),
            Err(ParseError::BadChecksum { .. })
        ));
    }

    #[test]
    fn write_request_contains_protocol_checksum() {
        let packet = write_register_request(0, 0x19, 0x12_34_56).unwrap();
        assert_eq!(packet, [0xA8, 0x19, 0x56, 0x34, 0x12, 0xA2]);
    }

    #[test]
    fn energy_tracker_distinguishes_wrap_from_reset() {
        let mut tracker = EnergyTracker::new(5_347).unwrap();
        assert_eq!(tracker.observe(0xFF_FFF0), CounterEvent::First);
        assert_eq!(tracker.observe(0x00_0010), CounterEvent::Wrapped(32));
        assert_eq!(
            tracker.observe(0x10_0000),
            CounterEvent::Advanced(0x0F_FFF0)
        );
        let total_before_reset = tracker.total_uwh();
        assert_eq!(tracker.observe(100), CounterEvent::Reset);
        assert_eq!(tracker.total_uwh(), total_before_reset);
    }

    #[test]
    fn energy_tracker_accumulates_and_restores_lifetime_energy() {
        let mut tracker = EnergyTracker::new(5_347).unwrap();
        assert_eq!(tracker.observe(0), CounterEvent::First);
        assert_eq!(tracker.observe(5_347), CounterEvent::Advanced(5_347));
        assert_eq!(tracker.total_uwh(), 1_000_000_000);

        tracker.restore_total_uwh(42_000_000);
        assert_eq!(tracker.observe(123), CounterEvent::First);
        assert_eq!(tracker.total_uwh(), 42_000_000);
        assert_eq!(tracker.observe(5_470), CounterEvent::Advanced(5_347));
        assert_eq!(tracker.total_uwh(), 1_042_000_000);
    }
}
