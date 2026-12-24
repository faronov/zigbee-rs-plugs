//! When the main loop may keep the control interrupt waiting, and what the plug
//! state costs over months.

mod common;

use std::collections::VecDeque;

use bl0942::{Calibration, Link, LinkEvent, Port, PortError};
use common::*;
use zigbee_plug_controller::{
    ControlService, ENERGY_STEP_UWH, FlashWork, MainLoopState, PlugState, StartUp, StateLog,
    Stored, StoredRelay,
};
use zigbee_plug_core::{Fault, ProtectionConfig, Reading, RetainedMark, StartupCause};

const LONG: u32 = 20_000;
const ERASES: [FlashWork; 3] = [
    FlashWork::EraseAhead,
    FlashWork::EraseSoon,
    FlashWork::EraseNow,
];
/// More than half of the allowed current, and nothing wrong with it.
const HIGH: Reading = Reading {
    current_ma: 12_000,
    active_power_mw: 2_760_000,
    ..GOOD
};

fn state(energy_uwh: u64) -> PlugState {
    PlugState {
        relay: StoredRelay::Closed,
        energy_uwh,
        ..PlugState::NEW
    }
}

/// Ask in every interrupt until `work` is allowed. Returns the waiting time and
/// whether the relay was closed at that moment.
fn wait_for(plug: &mut Plug, work: FlashWork) -> (u32, bool) {
    let start_ms = plug.now_ms;
    plug.main_loop = false;
    loop {
        if plug.service.allows(plug.now_ms, work) {
            return (plug.now_ms - start_ms, plug.relay_on());
        }
        assert!(plug.now_ms - start_ms < 60_000, "never allowed");
        plug.interrupt();
    }
}

// --- Moments ----------------------------------------------------------------

#[test]
fn nothing_is_written_or_erased_while_the_meter_answers() {
    for relay_on in [false, true] {
        let mut plug = Plug::on_for(LONG);
        plug.command(relay_on);
        plug.run(1_000);
        plug.service.note_meter(true);
        for work in ERASES.into_iter().chain([FlashWork::Page]) {
            assert!(!plug.service.allows(plug.now_ms, work), "{work:?}");
        }
        assert_eq!(
            plug.service.store(plug.now_ms, plug.main_state, true),
            Ok(Stored::MeterAnswers)
        );
        plug.service.note_meter(false);
        assert!(plug.service.allows(plug.now_ms, FlashWork::Page));
        assert!(plug.store_now());
    }
}

#[test]
fn an_open_relay_allows_every_erase_once_the_flash_agrees() {
    let mut plug = Plug::on_for(LONG);
    plug.main_loop = false;
    plug.flash.go_wrong(Glitch::Refused, 0, usize::MAX);
    let _ = plug.command(false);
    for work in ERASES {
        assert!(!plug.service.allows(plug.now_ms, work), "not withdrawn yet");
    }
    plug.flash.recover();
    plug.interrupt();
    for work in ERASES {
        assert!(plug.service.allows(plug.now_ms, work));
    }
}

#[test]
fn a_closed_relay_allows_an_erase_only_right_after_a_reading_and_when_it_is_needed() {
    let mut plug = Plug::on_for(LONG);
    plug.main_loop = false;
    let mut allowed = Vec::new();
    for _ in 0..200 {
        plug.interrupt();
        assert!(!plug.service.allows(plug.now_ms, FlashWork::EraseAhead));
        let soon = plug.service.allows(plug.now_ms, FlashWork::EraseSoon);
        assert_eq!(soon, plug.service.allows(plug.now_ms, FlashWork::EraseNow));
        if soon {
            allowed.push(plug.now_ms % 1_000);
        }
    }
    allowed.sort_unstable();
    allowed.dedup();
    assert_eq!(allowed, (0..=100).step_by(10).collect::<Vec<_>>());
}

#[test]
fn a_high_load_delays_an_erase_that_is_needed_now_for_15_s() {
    let mut plug = Plug::on_for(LONG);
    plug.meter = Meter::Reads(HIGH);
    plug.run(1_000);
    let (waited_ms, relay_on) = wait_for(&mut plug, FlashWork::EraseNow);
    assert!((15_000..=16_000).contains(&waited_ms) && relay_on);
    // The next one waits again.
    let (waited_ms, _) = wait_for(&mut plug, FlashWork::EraseNow);
    assert!((15_000..=16_000).contains(&waited_ms));
    for _ in 0..4_000 {
        plug.interrupt();
        assert!(!plug.service.allows(plug.now_ms, FlashWork::EraseSoon));
    }
}

/// The relay opens before anything is erased, whatever is wrong and however
/// long the erase has waited already.
#[test]
fn no_erase_happens_while_a_limit_is_exceeded() {
    for meter in [
        Meter::Reads(OVERLOAD),
        Meter::Reads(SURGE),
        Meter::Reads(SAG),
        Meter::Silent,
        Meter::Contradicts,
        Meter::Broken,
    ] {
        for waited_ms in [0, 14_000, 24_000] {
            let mut plug = Plug::on_for(LONG);
            plug.main_loop = false;
            // No moment comes while the application asks at the wrong times.
            for _ in 0..waited_ms / 10 {
                plug.interrupt();
                if plug.now_ms % 1_000 == 500 {
                    assert!(!plug.service.allows(plug.now_ms, FlashWork::EraseNow));
                }
            }
            plug.meter = meter;
            // The first bad reading.
            plug.run(1_000 - plug.now_ms % 1_000);
            let (_, relay_on) = wait_for(&mut plug, FlashWork::EraseNow);
            assert!(!relay_on);
            assert!(plug.service.is_secured());
            assert!(!plug.power_cut().relay_after_start().0);
        }
    }
}

/// Readings that stay doubtful but never trip.
#[test]
fn after_30_s_without_a_moment_the_relay_opens_for_the_erase() {
    let mut plug = Plug::on_for(LONG);
    plug.meter = Meter::Reads(Reading {
        suspect: true,
        ..GOOD
    });
    plug.run(1_000);
    let (waited_ms, relay_on) = wait_for(&mut plug, FlashWork::EraseNow);
    assert!((30_000..=30_020).contains(&waited_ms), "{waited_ms}");
    assert!(!relay_on);
    assert_eq!(plug.service.guard().fault(), Some(Fault::Storage));
}

/// Meter bytes on a UART with a FIFO of eight, in microseconds. The main loop
/// programs a page of the slowest flash whenever it may.
#[test]
fn a_page_never_costs_a_byte_of_the_meter() {
    const BYTE_US: u32 = 2_083;
    const PAGE_US: u32 = 7_000;

    #[derive(Default)]
    struct Uart {
        now_us: u32,
        coming: VecDeque<(u32, u8)>,
        fifo: VecDeque<u8>,
        fullest: usize,
    }
    impl Uart {
        fn run_to(&mut self, now_us: u32) {
            self.now_us = now_us;
            while self.coming.front().is_some_and(|(at, _)| *at <= now_us) {
                self.fifo.push_back(self.coming.pop_front().unwrap().1);
                self.fullest = self.fullest.max(self.fifo.len());
            }
        }
    }
    impl Port for Uart {
        fn read(&mut self) -> Result<Option<u8>, PortError> {
            Ok(self.fifo.pop_front())
        }
        fn write_request(&mut self, _: [u8; 2]) -> Result<(), PortError> {
            let mut frame = [0u8; 23];
            frame[0] = 0x55;
            let sum = frame[..22]
                .iter()
                .fold(0x58u8, |sum, b| sum.wrapping_add(*b));
            frame[22] = !sum;
            for (index, byte) in frame.into_iter().enumerate() {
                let at = self.now_us + 20_000 + (index as u32 + 1) * BYTE_US;
                self.coming.push_back((at, byte));
            }
            Ok(())
        }
        fn reset(&mut self) {
            self.fifo.clear();
        }
    }

    let flash = Flash::new(Nor::new());
    let mut service =
        ControlService::start(ProtectionConfig::DEFAULT, flash, StartupCause::PowerOn, 0).unwrap();
    let mut link = Link::new(0, Calibration::common_reference_board(), 0).unwrap();
    let mut uart = Uart::default();
    let (mut now_us, mut due_us, mut pages) = (0, 10_000, 0);
    // Every phase between the page and the interrupt.
    while now_us < 60_000_000 {
        if now_us >= due_us {
            uart.run_to(now_us);
            let event = link.poll(now_us / 1_000, &mut uart);
            assert_ne!(event, LinkEvent::Lost);
            service.note_meter(link.is_waiting());
            due_us = now_us + 10_000;
        } else if service.allows(now_us / 1_000, FlashWork::Page) {
            pages += 1;
            now_us += PAGE_US;
        }
        now_us += 137;
    }
    assert!(pages > 5_000);
    assert!(uart.fullest <= 6, "{}", uart.fullest);
}

// --- The plug state ---------------------------------------------------------

#[test]
fn every_mark_of_a_sector_comes_back_and_the_next_record_follows() {
    let flash = ByteFlash(Flash::new(Nor::new()));
    let open =
        |flash: &ByteFlash| StateLog::open(ByteFlash(Flash::new(flash.0.content()))).unwrap();
    let mut log = StateLog::open(flash.clone()).unwrap();
    log.make_room().unwrap();
    assert!(log.store(state(5)).unwrap());
    let mut marks = 0;
    while log.count_energy().unwrap() {
        marks += 1;
        let expected = state(5 + marks * ENERGY_STEP_UWH);
        assert_eq!(*log.state(), expected);
        if marks % 13 == 0 || marks < 500 {
            let mut next = open(&flash);
            assert_eq!(*next.state(), expected, "{marks}");
            // A record right after them, and still the same after it.
            if next.store(state(77)).unwrap() {
                assert_eq!(next.state().energy_uwh, 77);
            }
        }
    }
    assert_eq!(marks, 127 * 224);
    assert!(log.is_almost_full() && !log.has_room());
    assert!(!log.store(state(6)).unwrap(), "no erase on its own");
    assert_eq!(flash.0.content().erases, 1);
}

#[test]
fn words_that_can_be_programmed_once_count_seven_steps_a_slot() {
    let flash = Flash::new(Nor::new());
    let mut log = StateLog::open(flash.clone()).unwrap();
    log.make_room().unwrap();
    assert!(log.store(state(5)).unwrap());
    let mut marks = 0;
    while log.count_energy().unwrap() {
        marks += 1;
        let next = StateLog::open(Flash::new(flash.content())).unwrap();
        assert_eq!(next.state().energy_uwh, 5 + marks * ENERGY_STEP_UWH);
    }
    assert_eq!(marks, 127 * 7);
}

/// Cut anywhere in a mark, in the record after some marks, and in the erase of
/// the other sector: the energy is never more than one step off, the relay
/// state stays, and everything goes on.
#[test]
fn a_power_cut_costs_at_most_one_step() {
    for marks in [0u64, 1, 7, 8, 223, 224, 225] {
        for work in 0..3 {
            for steps in 0.. {
                let flash = ByteFlash(Flash::new(Nor::new()));
                let mut log = StateLog::open(flash.clone()).unwrap();
                log.make_room().unwrap();
                assert!(log.store(state(0)).unwrap());
                for _ in 0..marks {
                    assert!(log.count_energy().unwrap());
                }
                flash.0.cut_after(steps);
                let done = match work {
                    0 => log.count_energy().is_ok(),
                    1 => log.store(state(marks * ENERGY_STEP_UWH + 9)).is_ok(),
                    _ => log.make_room().is_ok(),
                };
                let mut next = StateLog::open(ByteFlash(Flash::new(flash.0.content()))).unwrap();
                let found = *next.state();
                assert_eq!(found.relay, StoredRelay::Closed);
                assert_eq!(found.fault, None);
                let steps_found = found.energy_uwh / ENERGY_STEP_UWH;
                assert!((marks..=marks + 1).contains(&steps_found), "{found:?}");
                // A withdrawal and a new record still work.
                next.withdraw_relay().unwrap();
                next.make_room().unwrap();
                assert!(next.store(state(1)).unwrap());
                if done {
                    break;
                }
            }
        }
    }
}

/// A load that is never switched off, with one pass of the main loop for every
/// 10 Wh. Returns the counted energy when the flash first falls behind.
fn months(reading: Reading, limit_kwh: u64) -> (u64, usize) {
    let flash = Flash::new(Nor::new());
    let mut service = ControlService::start(
        ProtectionConfig::DEFAULT,
        ByteFlash(flash.clone()),
        StartupCause::PowerOn,
        0,
    )
    .unwrap();
    let mut now_ms = 0;
    let mut second = |service: &mut ControlService<ByteFlash>| {
        now_ms += 1_000;
        service.guard_mut().on_reading(now_ms, reading);
        let _ = service.tick(now_ms, false);
        service.secure(now_ms);
        service.note_main_loop(now_ms);
        now_ms
    };
    for _ in 0..3 {
        second(&mut service);
    }
    let _ = service.exchange_relay(3_000, Some(true));
    let mut energy_uwh = 0;
    let erases = flash.content().erases;
    while energy_uwh < limit_kwh * 1_000_000_000 {
        let now_ms = second(&mut service);
        if energy_uwh > 0 {
            assert!(service.guard().relay_on());
        }
        energy_uwh += ENERGY_STEP_UWH;
        let state = MainLoopState {
            start_up: StartUp::Previous,
            energy_uwh,
        };
        let stored = service.store(now_ms, state, false).unwrap();
        if stored == Stored::NoRoom && !service.allows(now_ms, FlashWork::EraseSoon) {
            break;
        }
        let _ = service.make_room(now_ms, false).unwrap();
        assert!(energy_uwh - service.stored().energy_uwh <= 9 * ENERGY_STEP_UWH);
        assert!(
            !service.guard().is_settled(now_ms) || service.stored().restores() || now_ms < 60_000
        );
    }
    (energy_uwh / 1_000_000_000, flash.content().erases - erases)
}

#[test]
fn a_low_load_is_counted_for_years_and_a_high_one_for_560_kwh() {
    // 1 kW for four months: a sector for every 284 kWh.
    let (kwh, erases) = months(GOOD, 3_000);
    assert_eq!(kwh, 3_000);
    assert!((9..=11).contains(&erases), "{erases}");
    // Above half of the limit nothing is erased, and the relay stays closed.
    let (kwh, erases) = months(HIGH, 3_000);
    assert_eq!(erases, 0);
    assert!((560..=569).contains(&kwh), "{kwh}");
}

/// Both sectors are full and the load is high. What a restart must not find is
/// withdrawn all the same, and the exact record follows once the relay is open.
#[test]
fn a_full_log_still_forbids_and_catches_up_when_the_relay_opens() {
    let mut plug = Plug::on_for(LONG);
    plug.meter = Meter::Reads(HIGH);
    plug.run(1_000);
    while plug.store_now() {}
    assert_eq!(
        plug.service.store(plug.now_ms, plug.main_state, true),
        Ok(Stored::NoRoom)
    );
    assert!(plug.power_cut().relay_after_start().0);

    plug.set_start_up(StartUp::Off);
    plug.main_state.energy_uwh = 123_456_789;
    plug.main_pass();
    assert!(plug.relay_on());
    let next = plug.power_cut();
    assert!(!next.relay_after_start().0);

    let _ = plug.command(false);
    plug.run(11_000);
    let found = *plug.power_cut().start().service.stored();
    assert_eq!(found.energy_uwh, 123_456_789);
    assert_eq!(
        (found.relay, found.start_up),
        (StoredRelay::Open, StartUp::Off)
    );
}

/// Every way to open the relay leaves the exact energy, once and not again and
/// again.
#[test]
fn the_energy_is_exact_after_the_relay_has_opened() {
    let ways: [fn(&mut Plug); 3] = [
        |plug| {
            let _ = plug.command(false);
        },
        |plug| plug.meter = Meter::Reads(OVERLOAD),
        |plug| plug.meter = Meter::Silent,
    ];
    for open in ways {
        let mut plug = Plug::on_for(LONG);
        plug.main_state.energy_uwh = 3_333_333;
        plug.run(LONG);
        assert_eq!(plug.service.stored().energy_uwh, 0, "less than one step");
        open(&mut plug);
        plug.run(30_000);
        assert!(!plug.relay_on());
        assert_eq!(plug.service.stored().energy_uwh, 3_333_333);
        // The counter creeps with the relay open. At most one record more.
        plug.main_state.energy_uwh += 5;
        plug.run(30_000);
        let settled = *plug.service.stored();
        plug.main_state.energy_uwh += 5;
        plug.run(30_000);
        assert_eq!(*plug.service.stored(), settled);
    }
}

/// A slot that a power cut left half written ends its sector, so the next
/// one is needed soon, however empty this one is.
#[test]
fn a_half_written_slot_makes_the_next_sector_urgent() {
    let flash = Flash::new(Nor::new());
    let mut log = StateLog::open(flash.clone()).unwrap();
    log.make_room().unwrap();
    assert!(log.store(state(1)).unwrap());
    assert!(!log.is_almost_full());
    flash.cut_after(20);
    assert!(log.store(state(2)).is_err());
    let mut next = StateLog::open(Flash::new(flash.content())).unwrap();
    assert!(!next.store(state(2)).unwrap());
    assert!(next.is_almost_full());
    next.make_room().unwrap();
    assert!(next.store(state(2)).unwrap());
    assert!(!next.is_almost_full());
}

/// With a latched fault nothing changes, so nothing is written.
#[test]
fn a_latched_fault_writes_no_record_after_record() {
    for meter in [Meter::Reads(OVERLOAD), Meter::Silent, Meter::Broken] {
        let mut plug = Plug::on_for(LONG);
        plug.meter = meter;
        plug.run(40_000);
        assert!(plug.service.guard().fault().is_some());
        let settled = plug.flash.content().bytes;
        plug.run(600_000);
        assert!(plug.flash.content().bytes == settled);
    }
}

/// Cut at every step of a start after a hang: the erase that only makes room
/// never delays the record that keeps the relay open.
#[test]
fn a_start_after_a_hang_withdraws_before_it_erases() {
    let mut plug = Plug::on_for(LONG);
    let mut remains = plug.reset();
    remains.mark = RetainedMark::OTHER;
    assert!(plug.power_cut().relay_after_start().0);
    plug.main_loop = false;
    for steps in 0.. {
        let flash = Flash::new(remains.flash.clone());
        flash.cut_after(steps);
        let cause = RetainedMark::startup_cause(true, remains.mark);
        let started = ControlService::start(ProtectionConfig::DEFAULT, flash.clone(), cause, 0);
        let after = flash.content();
        if after.erases > remains.flash.erases {
            let log = StateLog::open(Flash::new(after.clone())).unwrap();
            assert!(!log.state().restores(), "{steps}");
        }
        if flash.0.borrow().steps_left > 0 {
            assert!(started.is_ok() && after.erases > remains.flash.erases);
            break;
        }
    }
}
