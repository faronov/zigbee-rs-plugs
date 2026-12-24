//! When the main loop may keep the control interrupt waiting, and what the plug
//! state costs over months.

mod common;

use std::collections::VecDeque;

use bl0942::{Calibration, Link, LinkEvent, Port, PortError};
use common::*;
use embedded_storage::nor_flash::NorFlash;
use zigbee_plug_controller::{
    ControlService, ENERGY_STEP_UWH, FlashWork, PlugState, Search, StartUp, StateLog, Stored,
    StoredRelay,
};
use zigbee_plug_core::{Fault, ProtectionConfig, Reading, RetainedMark, StartupCause};

const LONG: u32 = 20_000;
/// Sectors of the plug state on the TLSR8258.
const RING: usize = 8;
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
        if plug.allows(work) {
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
            assert!(!plug.allows(work), "{work:?}");
        }
        assert_eq!(
            plug.service.store(plug.now_ms, plug.main_state, true),
            Ok(Stored::MeterAnswers)
        );
        plug.service.note_meter(false);
        assert!(plug.allows(FlashWork::Page));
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
        assert!(!plug.allows(work), "not withdrawn yet");
    }
    plug.flash.recover();
    plug.interrupt();
    for work in ERASES {
        assert!(plug.allows(work));
    }
}

#[test]
fn a_closed_relay_allows_an_erase_only_right_after_a_reading_and_when_it_is_needed() {
    let mut plug = Plug::on_for(LONG);
    plug.main_loop = false;
    let mut allowed = Vec::new();
    for _ in 0..200 {
        plug.interrupt();
        assert!(!plug.allows(FlashWork::EraseAhead));
        let soon = plug.allows(FlashWork::EraseSoon);
        assert_eq!(soon, plug.allows(FlashWork::EraseNow));
        if soon {
            allowed.push(plug.now_ms % 1_000);
        }
    }
    allowed.sort_unstable();
    allowed.dedup();
    assert_eq!(allowed, (0..=100).step_by(10).collect::<Vec<_>>());
}

#[test]
fn a_high_load_delays_the_search_for_15_s_but_not_a_waiting_store() {
    let mut plug = Plug::on_for(LONG);
    plug.meter = Meter::Reads(HIGH);
    plug.run(1_000);
    for _ in 0..3 {
        // Each search waits anew.
        let (waited_ms, relay_on) = wait_for(&mut plug, FlashWork::EraseSoon);
        assert!((15_000..=16_000).contains(&waited_ms) && relay_on);
        plug.run(500);
        let (waited_ms, relay_on) = wait_for(&mut plug, FlashWork::EraseNow);
        assert!(waited_ms <= 1_000 && relay_on);
    }
    for _ in 0..4_000 {
        plug.interrupt();
        assert!(!plug.allows(FlashWork::EraseAhead));
    }
}

/// What the meter said with the relay open says nothing about the load. The
/// first reading that can count is taken a second after the relay closed.
#[test]
fn a_reading_from_before_the_relay_closed_allows_no_erase() {
    for phase_ms in (0..1_000).step_by(10) {
        let mut plug = Remains::new_plug().start();
        plug.main_loop = false;
        plug.run(3_000 + phase_ms);
        let _ = plug.command(true);
        while !plug.relay_on() {
            plug.interrupt();
        }
        let closed_ms = plug.now_ms;
        plug.meter = Meter::Reads(HIGH);
        let mut first_ms = None;
        for _ in 0..300 {
            for work in [FlashWork::EraseSoon, FlashWork::EraseNow] {
                if plug.allows(work) {
                    first_ms.get_or_insert(plug.now_ms - closed_ms);
                    assert_eq!(work, FlashWork::EraseNow, "a high load");
                }
            }
            plug.interrupt();
        }
        let first_ms = first_ms.unwrap();
        assert!(
            (1_000..=2_000).contains(&first_ms),
            "{phase_ms}: {first_ms}"
        );
    }
}

/// The background search never opens the relay, and the time it has searched
/// counts for a store that has to wait after all.
#[test]
fn a_search_in_the_background_has_no_deadline() {
    let mut plug = Plug::on_for(LONG);
    plug.meter = Meter::Reads(Reading {
        suspect: true,
        ..HIGH
    });
    plug.run(1_000);
    for _ in 0..10_000 {
        plug.interrupt();
        assert!(!plug.allows(FlashWork::EraseSoon));
    }
    assert!(plug.relay_on());
    plug.meter = Meter::Reads(HIGH);
    let (waited_ms, relay_on) = wait_for(&mut plug, FlashWork::EraseNow);
    assert!(waited_ms <= 1_000 && relay_on);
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
                    assert!(!plug.allows(FlashWork::EraseNow));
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
    const PAGE_US: u32 = 10_000;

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
        } else if service.allows(now_us / 1_000, FlashWork::Page, &mut Search::new()) {
            pages += 1;
            now_us += PAGE_US;
        }
        now_us += 137;
    }
    assert!(pages > 5_000);
    assert!(uart.fullest <= 6, "{}", uart.fullest);
}

// --- The plug state ---------------------------------------------------------

/// A load that is never switched off, second by second. Returns the
/// erases of the most worn sector, and how far the stored energy ever was behind.
fn run_for_days(watts: u32, days: u32) -> (usize, u64) {
    let flash = Flash::new(Nor::with_sectors(RING));
    let mut plug = Plug::on_for(LONG);
    let reading = Reading {
        current_ma: watts * 1_000 / 230,
        active_power_mw: watts as i32 * 1_000,
        ..GOOD
    };
    plug.service = ControlService::start(
        ProtectionConfig::DEFAULT,
        flash.clone(),
        StartupCause::PowerOn,
        plug.now_ms,
    )
    .unwrap();
    plug.meter = Meter::Reads(reading);
    plug.run(4_000);
    let _ = plug.command(true);
    plug.run(LONG);
    flash.0.borrow_mut().wear.fill(0);
    let mut behind_uwh = 0;
    for _ in 0..days * 86_400 {
        plug.now_ms += 990 - plug.now_ms % 1_000;
        plug.interrupt();
        plug.main_state.energy_uwh += u64::from(watts) * 1_000_000 / 3_600;
        plug.main_pass();
        assert!(plug.relay_on());
        behind_uwh = behind_uwh.max(plug.main_state.energy_uwh - plug.service.stored().energy_uwh);
    }
    assert!(plug.service.stored().restores());
    let worst = flash.content().wear.into_iter().max().unwrap();
    (worst, behind_uwh)
}

/// Energy is stored for weeks under any load, and the flash lasts: 100,000
/// erases of each of the eight sectors.
#[test]
fn a_constant_load_is_counted_for_weeks_and_years_of_flash() {
    for (watts, least_years) in [(3_680, 32), (1_840, 64), (100, 1_000)] {
        let (erases, behind_uwh) = run_for_days(watts, 21);
        let days = 21 * 100_000 / erases as u32;
        assert!(days >= least_years * 365, "{watts} W: {} years", days / 365);
        assert!(behind_uwh <= ENERGY_STEP_UWH + 2_100_000, "{behind_uwh}");
    }
}

/// Nothing is consumed: nothing is written, with the relay closed, open, or
/// without a meter, and however long the plug runs.
#[test]
fn nothing_is_written_while_nothing_is_consumed() {
    let idle = Reading {
        current_ma: 0,
        active_power_mw: 0,
        ..GOOD
    };
    for (on, meter) in [
        (true, Meter::Reads(idle)),
        (false, Meter::Reads(idle)),
        (false, Meter::Silent),
    ] {
        let mut plug = Plug::on_for(LONG);
        plug.meter = Meter::Reads(idle);
        plug.run(1_000);
        let _ = plug.command(on);
        plug.run(5_000);
        plug.meter = meter;
        plug.run(LONG);
        let (settled, calls) = (plug.flash.content().bytes, plug.flash.writes());
        for _ in 0..60 * 86_400 / 10 {
            plug.now_ms += 990;
            plug.interrupt();
            if on {
                assert!(plug.relay_on());
            }
            plug.main_pass();
        }
        assert!(plug.flash.content().bytes == settled);
        assert_eq!(plug.flash.writes(), calls);
    }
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

/// Every way to open the relay leaves the exact energy, also what the last
/// second before it used, which only the next reading tells. Then it is over.
#[test]
fn the_energy_is_exact_after_the_relay_has_opened() {
    let ways: [fn(&mut Plug); 2] = [
        |plug| {
            let _ = plug.command(false);
        },
        |plug| {
            plug.meter = Meter::Reads(OVERLOAD);
            while plug.relay_on() {
                plug.run(10);
            }
        },
    ];
    for open in ways {
        let mut plug = Plug::on_for(LONG);
        plug.run(550);
        plug.main_state.energy_uwh = 3_333_333;
        plug.run(LONG);
        assert_eq!(plug.service.stored().energy_uwh, 0, "less than one step");
        open(&mut plug);
        plug.run(100);
        // A record before the next reading does not end it.
        assert!(plug.store_now());
        assert_eq!(plug.service.stored().energy_uwh, 3_333_333);
        plug.main_state.energy_uwh += 700_000;
        plug.run(30_000);
        assert!(!plug.relay_on());
        assert_eq!(plug.service.stored().energy_uwh, 4_033_333);
        // The counter creeps with the relay open.
        plug.main_state.energy_uwh += 5;
        plug.run(30_000);
        assert_eq!(plug.service.stored().energy_uwh, 4_033_333);
    }
}

/// The relay trips while the meter is answering. That answer does not know the
/// last moment, so a record with it is not the final one.
#[test]
fn a_reading_from_before_the_opening_is_not_the_final_energy() {
    let mut plug = Plug::on_for(LONG);
    plug.main_loop = false;
    plug.meter = Meter::Reads(OVERLOAD);
    // The overload is stored before the trip, so the trip itself is no news.
    plug.run(3_000);
    plug.main_pass();
    while plug.relay_on() {
        plug.run(10);
    }
    assert!(!plug.service.guard().is_measured());
    // The answer to the last request before the trip.
    plug.run(1_000);
    assert!(!plug.service.guard().is_measured());
    plug.main_state.energy_uwh = 5_000_000;
    plug.main_state.energy_is_measured = plug.service.guard().is_measured();
    assert!(plug.store_now());
    // The next one is about the open relay.
    plug.run(1_000);
    assert!(plug.service.guard().is_measured());
    plug.main_state.energy_uwh = 5_700_000;
    plug.main_state.energy_is_measured = true;
    plug.main_loop = true;
    plug.run(12_000);
    assert_eq!(plug.service.stored().energy_uwh, 5_700_000);
}

/// The record at the opening finds no room. The request stays.
#[test]
fn the_exact_energy_waits_for_room() {
    let mut plug = Plug::on_for(LONG);
    plug.meter = Meter::Reads(HIGH);
    plug.run(1_000);
    while plug.store_now() {}
    plug.main_state.energy_uwh = 777;
    plug.main_loop = false;
    let _ = plug.command(false);
    plug.run(12_000);
    for _ in 0..3 {
        assert_eq!(
            plug.service.store(plug.now_ms, plug.main_state, false),
            Ok(Stored::NoRoom)
        );
    }
    plug.main_loop = true;
    plug.run(1_000);
    assert_eq!(plug.service.stored().energy_uwh, 777);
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

/// Cut at every step of a start after a hang, with room in the sector and with
/// a full one: no erase begins while the flash still permits to close the relay.
#[test]
fn a_start_after_a_hang_withdraws_before_it_erases() {
    for full in [false, true] {
        let mut plug = Plug::on_for(LONG);
        while full && plug.store_now() {}
        assert!(plug.service.stored().restores());
        let mut remains = plug.reset();
        remains.mark = RetainedMark::OTHER;
        for steps in 0.. {
            let flash = Flash::new(remains.flash.clone());
            flash.cut_after(steps);
            let cause = RetainedMark::startup_cause(true, remains.mark);
            let started = ControlService::start(ProtectionConfig::DEFAULT, flash.clone(), cause, 0);
            let after = flash.content();
            if after.erases > remains.flash.erases {
                let log = StateLog::open(Flash::new(after.clone())).unwrap();
                assert!(!log.state().restores(), "{full} {steps}");
            }
            if flash.0.borrow().steps_left > 0 {
                assert!(started.is_ok() && after.erases > remains.flash.erases);
                break;
            }
        }
    }
}

/// The flash refuses the withdrawal: then nothing is erased either.
#[test]
fn a_start_that_cannot_withdraw_does_not_erase() {
    let mut plug = Plug::on_for(LONG);
    while plug.store_now() {}
    let mut remains = plug.reset();
    remains.mark = RetainedMark::OTHER;
    let flash = Flash::new(remains.flash.clone());
    flash.go_wrong(Glitch::Refused, 0, usize::MAX);
    let cause = RetainedMark::startup_cause(true, remains.mark);
    // Reads work, or it would not start at all.
    let service =
        ControlService::start(ProtectionConfig::DEFAULT, flash.clone(), cause, 0).unwrap();
    assert_eq!(service.guard().fault(), Some(Fault::Storage));
    assert_eq!(flash.content().erases, remains.flash.erases);
    assert!(
        StateLog::open(Flash::new(flash.content()))
            .unwrap()
            .state()
            .restores()
    );

    // Nor does any other journal, as long as the flash refuses.
    let mut service = service;
    let mut search = Search::new();
    for now_ms in (0..5_000).step_by(10) {
        for work in ERASES {
            assert!(
                !service.allows(now_ms, work, &mut search),
                "{now_ms} {work:?}"
            );
        }
        assert!(!service.is_secured());
        let _ = service.tick(now_ms, false);
        service.secure(now_ms);
    }
    flash.recover();
    service.secure(5_000);
    let found = StateLog::open(Flash::new(flash.content())).unwrap();
    assert!(!found.state().restores());
    for work in ERASES {
        assert!(service.allows(5_000, work, &mut search));
    }
}

/// Stock leaves its lock bits behind. The chip then ignores every write without
/// a word; only reading back finds out.
#[test]
fn a_locked_chip_keeps_the_relay_open() {
    let flash = Flash::new(Nor::new());
    flash.go_wrong(Glitch::Locked, 0, usize::MAX);
    let mut plug = Plug::start_on(flash, &Remains::new_plug(), Meter::Reads(GOOD));
    assert_eq!(plug.service.guard().fault(), Some(Fault::Storage));
    let _ = plug.command(true);
    plug.press(100);
    let _ = plug.command(true);
    plug.run(30_000);
    assert!(!plug.relay_on());
}

/// A constant in the flash is no source for a write on the TLSR8258.
#[test]
#[should_panic(expected = "not in SRAM")]
fn the_flash_model_refuses_a_constant() {
    static MARK: [u8; 4] = [0; 4];
    let _ = Flash::new(Nor::new()).write(0, &MARK);
}

#[test]
#[should_panic(expected = "programmed twice")]
fn the_flash_model_programs_a_byte_once() {
    let mut flash = ByteFlash(Flash::new(Nor::new()));
    let (first, second) = ([0xFE], [0xFC]);
    let _ = flash.write(9, &first);
    let _ = flash.write(9, &second);
}
