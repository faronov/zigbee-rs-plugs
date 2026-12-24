//! Request/response link with packet deadlines, built to run in an interrupt.
//!
//! [`Link::poll`] is called at a steady cadence (every 10 ms). At 4800 baud a
//! byte takes about 2 ms, so one call has at most five new bytes to drain and
//! a UART FIFO of eight is enough. A frame that is not complete before its
//! deadline is dropped as a whole and the next request starts from scratch.

use crate::{
    Calibration, ConfigError, FeedResult, Implausible, Measurement, Plausibility, RawFrame,
    StreamParser, Verdict, full_packet_request,
};

/// Interval between two requests. [`Plausibility::request_interval_ms`] shortens
/// it after an odd fast current.
pub const REQUEST_INTERVAL_MS: u32 = 1_000;
/// Time from a request to its complete 23-byte frame. The transfer takes
/// 48 ms after at most 16 ms of chip delay.
pub const RESPONSE_DEADLINE_MS: u32 = 200;

/// The serial port behind a [`Link`].
pub trait Port {
    /// Next received byte. `Err` reports a framing or overrun error.
    fn read(&mut self) -> Result<Option<u8>, PortError>;

    /// Queue both request bytes back to back, or neither.
    ///
    /// The chip resets its UART when more than 20 ms pass between them
    /// (BL0942 datasheet V1.06, 3.2.7).
    fn write_request(&mut self, bytes: [u8; 2]) -> Result<(), PortError>;

    /// Reinitialize the port and drop everything buffered.
    fn reset(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortError;

/// One complete frame that may be true.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub frame: RawFrame,
    pub measurement: Measurement,
    /// See [`Verdict::Suspect`].
    pub suspect: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEvent {
    Idle,
    Reading(Reading),
    /// A checksum-valid frame that contradicts itself.
    Implausible(Implausible),
    /// The same, confirmed over several frames.
    Broken(Implausible),
    /// No valid frame before the deadline, or a port error.
    Lost,
}

pub struct Link {
    address: u8,
    parser: StreamParser,
    calibration: Calibration,
    plausibility: Plausibility,
    requested_at_ms: u32,
    waiting: bool,
}

impl Link {
    /// The first request goes out with the first poll.
    pub fn new(address: u8, calibration: Calibration, now_ms: u32) -> Result<Self, ConfigError> {
        Ok(Self {
            address,
            parser: StreamParser::new(address)?,
            calibration,
            plausibility: Plausibility::new(calibration),
            requested_at_ms: now_ms.wrapping_sub(REQUEST_INTERVAL_MS),
            waiting: false,
        })
    }

    /// A request was sent and its answer is still to come.
    pub const fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// See [`Plausibility::counts`].
    pub const fn energy_counts(&self) -> u32 {
        self.plausibility.counts()
    }

    pub fn poll(&mut self, now_ms: u32, port: &mut impl Port) -> LinkEvent {
        let since_request = now_ms.wrapping_sub(self.requested_at_ms);
        if !self.waiting {
            if since_request < self.plausibility.request_interval_ms() {
                return LinkEvent::Idle;
            }
            self.requested_at_ms = now_ms;
            return self.request(port);
        }

        // Before the bytes: a frame that is complete but late says nothing
        // about now.
        if since_request >= RESPONSE_DEADLINE_MS {
            return self.lose(port);
        }
        // Bounded: a FIFO holds eight bytes, a frame 23.
        for _ in 0..crate::FRAME_LEN {
            match port.read() {
                Ok(Some(byte)) => {
                    if let FeedResult::Frame(frame) = self.parser.push(byte) {
                        self.waiting = false;
                        return self.judge(now_ms, frame);
                    }
                }
                Ok(None) => break,
                Err(PortError) => return self.lose(port),
            }
        }
        LinkEvent::Idle
    }

    fn request(&mut self, port: &mut impl Port) -> LinkEvent {
        // Bytes left over from an earlier exchange never join the new frame.
        self.parser.clear();
        for _ in 0..crate::FRAME_LEN {
            match port.read() {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(PortError) => return self.lose(port),
            }
        }
        let Ok(bytes) = full_packet_request(self.address) else {
            return self.lose(port);
        };
        if port.write_request(bytes).is_err() {
            return self.lose(port);
        }
        self.waiting = true;
        LinkEvent::Idle
    }

    fn lose(&mut self, port: &mut impl Port) -> LinkEvent {
        self.waiting = false;
        self.parser.clear();
        port.reset();
        LinkEvent::Lost
    }

    fn judge(&mut self, now_ms: u32, frame: RawFrame) -> LinkEvent {
        let measurement = Measurement::from_raw(frame, self.calibration);
        match self.plausibility.check(now_ms, frame, measurement) {
            Verdict::Contradiction(reason) => LinkEvent::Implausible(reason),
            Verdict::Broken(reason) => LinkEvent::Broken(reason),
            verdict => LinkEvent::Reading(Reading {
                frame,
                measurement,
                suspect: verdict == Verdict::Suspect,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::encode;

    extern crate std;
    use std::collections::VecDeque;
    use std::vec::Vec;

    #[derive(Default)]
    struct FakePort {
        rx: VecDeque<u8>,
        requests: Vec<[u8; 2]>,
        resets: usize,
        fail_read: bool,
        fail_write: bool,
    }

    impl Port for FakePort {
        fn read(&mut self) -> Result<Option<u8>, PortError> {
            if self.fail_read {
                return Err(PortError);
            }
            Ok(self.rx.pop_front())
        }

        fn write_request(&mut self, bytes: [u8; 2]) -> Result<(), PortError> {
            if self.fail_write {
                return Err(PortError);
            }
            self.requests.push(bytes);
            Ok(())
        }

        fn reset(&mut self) {
            self.resets += 1;
            self.rx.clear();
        }
    }

    fn link() -> Link {
        Link::new(0, Calibration::common_reference_board(), 0).unwrap()
    }

    #[test]
    fn a_frame_completed_after_its_deadline_is_dropped() {
        let mut link = link();
        let mut port = FakePort::default();
        let bytes = encode(0, idle_frame());
        assert_eq!(link.poll(0, &mut port), LinkEvent::Idle);
        port.rx.extend(&bytes[..18]);
        assert_eq!(link.poll(50, &mut port), LinkEvent::Idle);
        // The interrupt comes late and finds the rest in the FIFO.
        port.rx.extend(&bytes[18..]);
        assert_eq!(
            link.poll(RESPONSE_DEADLINE_MS + 20, &mut port),
            LinkEvent::Lost
        );
        assert!(port.rx.is_empty());
    }

    fn idle_frame() -> RawFrame {
        RawFrame {
            current_rms: 0,
            voltage_rms: 15_883 * 230,
            current_fast_rms: 0,
            active_power: 0,
            energy_counter: 0,
            frequency_period: 20_000,
            status: 0,
        }
    }

    #[test]
    fn one_poll_sends_the_whole_request_and_a_trickled_frame_is_read() {
        let mut link = link();
        let mut port = FakePort::default();
        assert_eq!(link.poll(0, &mut port), LinkEvent::Idle);
        assert_eq!(port.requests, [[0x58, 0xAA]]);
        assert!(link.is_waiting());

        let bytes = encode(0, idle_frame());
        let mut now = 20;
        let mut chunks = bytes.chunks(5).peekable();
        while let Some(chunk) = chunks.next() {
            port.rx.extend(chunk);
            let event = link.poll(now, &mut port);
            if chunks.peek().is_some() {
                assert_eq!(event, LinkEvent::Idle);
            } else {
                assert!(matches!(event, LinkEvent::Reading(_)));
            }
            now += 10;
        }
        assert!(!link.is_waiting());
        // The next request keeps its cadence, measured from the last request.
        assert_eq!(link.poll(990, &mut port), LinkEvent::Idle);
        assert_eq!(port.requests.len(), 1);
        link.poll(1_000, &mut port);
        assert_eq!(port.requests.len(), 2);
    }

    #[test]
    fn an_incomplete_frame_is_dropped_at_its_deadline_and_never_joined() {
        let mut link = link();
        let mut port = FakePort::default();
        link.poll(0, &mut port);
        let bytes = encode(0, idle_frame());
        port.rx.extend(&bytes[..15]);
        assert_eq!(link.poll(50, &mut port), LinkEvent::Idle);
        assert_eq!(link.poll(190, &mut port), LinkEvent::Idle);
        assert_eq!(link.poll(200, &mut port), LinkEvent::Lost);
        assert_eq!(port.resets, 1);

        // The tail arrives late, then a fresh exchange succeeds.
        port.rx.extend(&bytes[15..]);
        assert_eq!(link.poll(1_000, &mut port), LinkEvent::Idle);
        assert_eq!(port.requests.len(), 2);
        port.rx.extend(&bytes);
        assert!(matches!(link.poll(1_050, &mut port), LinkEvent::Reading(_)));
    }

    #[test]
    fn silence_and_port_errors_are_reported_once_per_request() {
        let mut link = link();
        let mut port = FakePort::default();
        let mut lost = 0;
        for tick in 0..500u32 {
            lost += usize::from(link.poll(tick * 10, &mut port) == LinkEvent::Lost);
        }
        assert_eq!((port.requests.len(), lost), (5, 5));

        port.fail_write = true;
        assert_eq!(link.poll(5_000, &mut port), LinkEvent::Lost);
        assert_eq!(link.poll(5_010, &mut port), LinkEvent::Idle);
        port.fail_write = false;
        port.fail_read = true;
        assert_eq!(link.poll(6_000, &mut port), LinkEvent::Lost);
    }

    #[test]
    fn a_contradictory_frame_is_not_a_reading() {
        let mut link = link();
        let mut port = FakePort::default();
        link.poll(0, &mut port);
        let frame = RawFrame {
            active_power: 623 * 1_000,
            ..idle_frame()
        };
        port.rx.extend(&encode(0, frame));
        assert_eq!(
            link.poll(50, &mut port),
            LinkEvent::Implausible(Implausible::PowerAboveApparent)
        );
    }

    #[test]
    fn cadence_survives_a_clock_wrap() {
        let mut link = Link::new(0, Calibration::common_reference_board(), u32::MAX - 500).unwrap();
        let mut port = FakePort::default();
        link.poll(u32::MAX - 500, &mut port);
        port.rx.extend(&encode(0, idle_frame()));
        assert!(matches!(
            link.poll(u32::MAX - 440, &mut port),
            LinkEvent::Reading(_)
        ));
        assert_eq!(link.poll(400, &mut port), LinkEvent::Idle);
        assert_eq!(port.requests.len(), 1);
        link.poll(500, &mut port);
        assert_eq!(port.requests.len(), 2);
    }
}
