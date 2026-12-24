//! The network stack's own journals on sectors that are erased ahead of time.

#[path = "../../../plug-controller/tests/common/mod.rs"]
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{ByteFlash, Flash, GOOD, Glitch, Meter, Nor, Plug, Remains};
use plug_router_app::{Prepared, SpareSector};
use zigbee_aps::security::{ApsKeyType, ApsReplayCounter, ApsReplayOrigin};
use zigbee_plug_controller::{FlashWork, Moments, Sectors};
use zigbee_plug_core::Reading;
use zigbee_runtime::child_store::{
    ChildTableJournal, ChildTableStore, PersistentChild, PersistentChildTable,
};
use zigbee_runtime::security_journal::SecurityStateJournal;
use zigbee_runtime::security_store::{
    PersistentReplayCounter, PersistentSecurityState, ReplayCounterTombstone, SecurityStateStore,
};

const SECTOR_B: u32 = 4096;

/// Stands for the control service: records every request, and refuses some.
#[derive(Clone, Default)]
struct Door {
    done: Rc<RefCell<Vec<FlashWork>>>,
    refused: Rc<RefCell<Vec<FlashWork>>>,
    /// Requests to refuse before the next one passes.
    waits: Rc<Cell<usize>>,
    never_ahead: Rc<Cell<bool>>,
}

impl Door {
    fn erases(&self) -> Vec<FlashWork> {
        let mut done = self.done.borrow().clone();
        done.retain(|work| *work != FlashWork::Page);
        done
    }
}

impl Moments for Door {
    fn run<R>(&mut self, work: FlashWork, step: &mut impl FnMut() -> R) -> Option<R> {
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

type Security = Prepared<SecurityStateJournal<Sectors<ByteFlash, Door>>>;
type Children = Prepared<ChildTableJournal<Sectors<ByteFlash, Door>>>;

fn security(flash: &Flash, door: &Door) -> Security {
    let sectors = Sectors::new(ByteFlash(flash.clone()), door.clone());
    Prepared::new(SecurityStateJournal::new(sectors, 0, SECTOR_B))
}

fn children(flash: &Flash, door: &Door) -> Children {
    let sectors = Sectors::new(ByteFlash(flash.clone()), door.clone());
    Prepared::new(ChildTableJournal::new(sectors, 0, SECTOR_B))
}

fn state(counter: u32) -> PersistentSecurityState {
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

fn replay(partner: u8, counter: u32) -> PersistentReplayCounter {
    PersistentReplayCounter::Aps(ApsReplayCounter {
        origin: ApsReplayOrigin::KeyPair {
            partner: [partner; 8],
            key_type: ApsKeyType::TrustCenterLinkKey,
        },
        key_fingerprint: 0x1234_5678,
        counter,
    })
}

/// What the next start reads: the counter limit and the replay floor of each
/// partner.
fn found(nor: Nor) -> (u32, Vec<(u8, u32)>) {
    let mut journal = SecurityStateJournal::new(ByteFlash(Flash::new(nor)), 0, SECTOR_B);
    let limit = journal
        .load()
        .unwrap()
        .map_or(0, |state| state.global_counter_limit);
    let mut floors = Vec::new();
    journal
        .visit_replay_counters(&mut |counter| {
            let PersistentReplayCounter::Aps(ApsReplayCounter {
                origin: ApsReplayOrigin::KeyPair { partner, .. },
                counter,
                ..
            }) = counter
            else {
                panic!("unexpected {counter:?}");
            };
            floors.push((partner[0], counter));
        })
        .unwrap();
    floors.sort_unstable();
    (limit, floors)
}

fn table(short_address: u16) -> PersistentChildTable {
    let mut table = PersistentChildTable::new([0xBB; 8]);
    table
        .push(PersistentChild {
            ieee_address: [0x22; 8],
            short_address,
            rx_on_when_idle: false,
            security_capable: true,
            is_router: false,
            end_device_timeout: 8,
            removal_pending: false,
            removal_attempts: 0,
            reassignment_address: None,
            departure_pending: false,
        })
        .unwrap();
    table
}

fn found_table(nor: Nor) -> Option<PersistentChildTable> {
    ChildTableJournal::new(ByteFlash(Flash::new(nor)), 0, SECTOR_B)
        .load()
        .unwrap()
}

/// Everything the runtime does with the journal, for many sectors, and the main
/// loop in between.
#[test]
fn no_store_of_a_running_plug_waits_for_an_erase() {
    let (flash, door) = (Flash::new(Nor::new()), Door::default());
    let mut journal = security(&flash, &door);
    journal.store(&state(1)).unwrap();
    assert_eq!(door.erases(), [FlashWork::EraseNow], "the very first");
    door.done.borrow_mut().clear();
    for round in 2..600 {
        journal.prepare();
        journal.store(&state(round)).unwrap();
        journal.prepare();
        journal.commit_replay_counter(replay(1, round)).unwrap();
        journal.commit_replay_counter(replay(2, 2 * round)).unwrap();
        journal.prepare();
        if round % 7 == 0 {
            let gone = ReplayCounterTombstone::ReplayDomain(replay(2, 0));
            journal.tombstone_replay_counters(gone).unwrap();
            assert_eq!(found(flash.content()), (round, vec![(1, round)]));
        } else {
            let expected = vec![(1, round), (2, 2 * round)];
            assert_eq!(found(flash.content()), (round, expected));
        }
    }
    let erases = door.erases();
    assert!(erases.len() > 30, "{}", erases.len());
    assert!(erases.iter().all(|work| *work == FlashWork::EraseAhead));

    let (flash, door) = (Flash::new(Nor::new()), Door::default());
    let mut journal = children(&flash, &door);
    journal.store(&table(1)).unwrap();
    door.done.borrow_mut().clear();
    for round in 2..100 {
        journal.prepare();
        journal.store(&table(round)).unwrap();
        assert_eq!(found_table(flash.content()), Some(table(round)));
    }
    let erases = door.erases();
    assert!(erases.len() > 10);
    assert!(erases.iter().all(|work| *work == FlashWork::EraseAhead));
}

/// The relay stays closed: the wish becomes urgent, and in the end the store
/// waits. It returns only when the data is in the flash.
#[test]
fn a_store_that_needs_an_erase_waits_for_the_moment() {
    let (flash, door) = (Flash::new(Nor::new()), Door::default());
    door.never_ahead.set(true);
    let mut journal = security(&flash, &door);
    journal.store(&state(1)).unwrap();
    door.done.borrow_mut().clear();
    for round in 2..=32 {
        journal.prepare();
        journal.store(&state(round)).unwrap();
    }
    let refused = door.refused.borrow().clone();
    let ahead = refused
        .iter()
        .take_while(|work| **work == FlashWork::EraseAhead)
        .count();
    assert_eq!(ahead, 23, "24 of 32 slots are three quarters");
    assert!(
        refused[ahead..]
            .iter()
            .all(|work| *work == FlashWork::EraseSoon)
    );
    assert!(door.erases().is_empty());

    door.waits.set(1_000);
    journal.store(&state(33)).unwrap();
    assert_eq!(door.waits.get(), 0);
    assert_eq!(door.erases(), [FlashWork::EraseNow]);
    assert_eq!(found(flash.content()).0, 33);
}

/// A cut anywhere in the erase, the stores and the replay floors around the
/// change of sectors. Nothing that was reported as stored gets lost.
#[test]
fn a_power_cut_never_loses_what_was_stored() {
    for fill in 28..36 {
        let (flash, door) = (Flash::new(Nor::new()), Door::default());
        door.never_ahead.set(fill % 2 == 0);
        let mut journal = security(&flash, &door);
        for round in 1..=fill {
            journal.prepare();
            journal.store(&state(round)).unwrap();
        }
        let start = flash.content();
        for steps in (0..).step_by(3) {
            let (flash, door) = (Flash::new(start.clone()), Door::default());
            let mut journal = security(&flash, &door);
            // The first store after a start tells where the newest record is.
            journal.store(&state(100)).unwrap();
            let (mut limit, mut floor) = (100, 0);
            flash.cut_after(steps);
            let mut cut = false;
            for round in 101..105 {
                journal.prepare();
                if journal.store(&state(round)).is_err() {
                    cut = true;
                    break;
                }
                limit = round;
                if journal.commit_replay_counter(replay(1, round)).is_err() {
                    cut = true;
                    break;
                }
                floor = round;
            }
            let (found_limit, floors) = found(flash.content());
            assert!(found_limit == limit || found_limit == limit + 1);
            let found_floor = floors.first().map_or(0, |(_, floor)| *floor);
            assert!(found_floor == floor || found_floor == floor + 1 || found_floor == limit);
            if !cut {
                break;
            }
        }
    }
}

#[test]
fn a_power_cut_never_loses_the_children() {
    for fill in 6..=10 {
        let flash = Flash::new(Nor::new());
        let mut journal = children(&flash, &Door::default());
        for round in 1..=fill {
            journal.store(&table(round)).unwrap();
        }
        let start = flash.content();
        for steps in (0..).step_by(3) {
            let flash = Flash::new(start.clone());
            let mut journal = children(&flash, &Door::default());
            journal.store(&table(100)).unwrap();
            flash.cut_after(steps);
            let mut stored = 100;
            for round in 101..104 {
                journal.prepare();
                if journal.store(&table(round)).is_err() {
                    break;
                }
                stored = round;
            }
            let found = found_table(flash.content()).unwrap();
            assert!(found == table(stored) || found == table(stored + 1));
            if stored == 103 {
                break;
            }
        }
    }
}

/// After an error nobody knows where the newest record is, so nothing is erased
/// until the next store has succeeded.
#[test]
fn nothing_is_erased_ahead_on_a_guess() {
    for glitch in [Glitch::Unreadable, Glitch::Refused, Glitch::Partial(9)] {
        for fill in [3, 15, 16, 17, 31, 32] {
            for skip in 0..150 {
                let (flash, door) = (Flash::new(Nor::new()), Door::default());
                let mut journal = security(&flash, &door);
                journal.prepare();
                assert!(door.erases().is_empty(), "nothing is known after a start");
                for round in 1..=fill {
                    journal.store(&state(round)).unwrap();
                    if round == 1 {
                        journal.commit_replay_counter(replay(1, 9)).unwrap();
                    }
                }
                flash.go_wrong(glitch, skip, 1);
                let stored = journal.store(&state(50)).is_ok();
                flash.recover();
                // Known already: succeeds without writing, and proves nothing.
                journal.commit_replay_counter(replay(1, 5)).unwrap();
                let before = door.erases().len();
                journal.prepare();
                assert_eq!(door.erases().len() - before, usize::from(stored));
                let (limit, _) = found(flash.content());
                assert!(limit == 50 || (!stored && limit == fill), "{limit}");

                journal.store(&state(60)).unwrap();
                journal.prepare();
                assert_eq!(found(flash.content()).0, 60);
            }
        }
    }
}

/// A plug and its main loop. A refused request lets 10 ms pass, an erase takes
/// 0.8 s in which nothing else runs.
#[derive(Clone)]
struct Heater {
    plug: Rc<RefCell<Plug>>,
    erases: Rc<Cell<u32>>,
    /// How often the main loop had to wait, and the longest time in one go.
    waits: Rc<Cell<u32>>,
    waiting_ms: Rc<Cell<u32>>,
    longest_ms: Rc<Cell<u32>>,
}

impl Heater {
    fn interrupt(plug: &mut Plug) {
        plug.interrupt();
        // The answer comes in just before every full second.
        plug.service.note_meter(plug.now_ms % 1_000 >= 930);
    }
}

impl Moments for Heater {
    fn run<R>(&mut self, work: FlashWork, step: &mut impl FnMut() -> R) -> Option<R> {
        let plug = &mut *self.plug.borrow_mut();
        if !plug.service.allows(plug.now_ms, work) {
            if work == FlashWork::EraseNow || work == FlashWork::Page {
                self.waits.set(self.waits.get() + 1);
                self.waiting_ms.set(self.waiting_ms.get() + 10);
                self.longest_ms
                    .set(self.longest_ms.get().max(self.waiting_ms.get()));
                Self::interrupt(plug);
            }
            return None;
        }
        self.waiting_ms.set(0);
        let result = step();
        if work != FlashWork::Page {
            self.erases.set(self.erases.get() + 1);
            plug.now_ms += 800;
        }
        Some(result)
    }
}

/// Start a plug on these two journals and switch the heater on. It runs without
/// a break on the busiest router: a full sector of frame counters every four
/// hours, and a child that comes and goes. Returns the number of erases.
fn heat(flashes: [Nor; 2], current_ma: u32, days: u32) -> u32 {
    let mut plug = Remains::new_plug().start();
    plug.run(2_000);
    let heater = Heater {
        plug: Rc::new(RefCell::new(plug)),
        erases: Rc::default(),
        waits: Rc::default(),
        waiting_ms: Rc::default(),
        longest_ms: Rc::default(),
    };
    let flashes = flashes.map(Flash::new);
    let sectors = |flash: &Flash| Sectors::new(ByteFlash(flash.clone()), heater.clone());
    let mut security = Prepared::new(SecurityStateJournal::new(sectors(&flashes[0]), 0, SECTOR_B));
    let mut children = Prepared::new(ChildTableJournal::new(sectors(&flashes[1]), 0, SECTOR_B));
    let (first_limit, _) = found(flashes[0].content());
    let first_table = found_table(flashes[1].content());
    security.locate();
    children.locate();
    assert_eq!(found(flashes[0].content()).0, first_limit);
    assert_eq!(found_table(flashes[1].content()), first_table);
    {
        let plug = &mut *heater.plug.borrow_mut();
        plug.meter = Meter::Reads(Reading {
            current_ma,
            active_power_mw: current_ma as i32 * 230,
            ..GOOD
        });
        let _ = plug.command(true);
        plug.run(1_000 - plug.now_ms % 1_000);
        plug.run(4_000);
        assert!(plug.relay_on());
    }
    heater.erases.set(0);

    let mut limit = first_limit;
    for minute in 0..days * 24 * 60 {
        // Half a second after a reading: an erase would have to wait.
        heater.plug.borrow_mut().run(500);
        if minute % 15 == 0 {
            limit += 1;
            security.store(&state(limit)).unwrap();
            security.commit_replay_counter(replay(1, limit)).unwrap();
        }
        if minute % 180 == 0 {
            children.store(&table(minute as u16 + 1)).unwrap();
        }
        for _ in 0..60 {
            let plug = &mut *heater.plug.borrow_mut();
            plug.main_state.energy_uwh += u64::from(current_ma) * 230 / 3_600;
            plug.main_pass();
            plug.now_ms += 990 - plug.now_ms % 1_000;
            Heater::interrupt(plug);
            assert!(plug.relay_on(), "{:?}", plug.service.guard().fault());
        }
        security.prepare();
        children.prepare();
    }
    assert_eq!(heater.waits.get(), 0, "the main loop waited");
    assert_eq!(found(flashes[0].content()), (limit, vec![(1, limit)]));
    let plug = heater.plug.borrow();
    assert_eq!(plug.service.guard().fault(), None);
    assert!(plug.service.stored().restores());
    let behind_uwh = plug.main_state.energy_uwh - plug.service.stored().energy_uwh;
    assert!(behind_uwh < 12_000_000, "{behind_uwh}");
    heater.erases.get()
}

/// Four weeks of constant load: the relay never opens for a journal, and the
/// main loop never stands still for one.
#[test]
fn a_constant_load_neither_goes_off_nor_stops_the_network() {
    for current_ma in [4_000, 8_001, 12_000, 15_900] {
        let erases = heat([Nor::new(), Nor::new()], current_ma, 28);
        assert!(erases > 150, "{erases}");
    }
}

/// The same after a restart, wherever the journals stand.
#[test]
fn no_store_waits_after_a_start_at_any_fill_level() {
    for fill in 0..=35 {
        let flashes = [Flash::new(Nor::new()), Flash::new(Nor::new())];
        let mut counters = security(&flashes[0], &Door::default());
        let mut family = children(&flashes[1], &Door::default());
        for round in 1..=fill {
            counters.store(&state(round)).unwrap();
            family.store(&table(round as u16)).unwrap();
        }
        heat(flashes.map(|flash| flash.content()), 12_000, 2);
    }
}

/// Many children change at once, faster than the last quarter of a sector
/// lasts. A store then waits for the next reading, not for a low load.
#[test]
fn a_burst_waits_for_the_next_reading_at_most() {
    let mut plug = Plug::on_for(20_000);
    plug.meter = Meter::Reads(Reading {
        current_ma: 15_900,
        active_power_mw: 3_657_000,
        ..GOOD
    });
    plug.run(1_000);
    let heater = Heater {
        plug: Rc::new(RefCell::new(plug)),
        erases: Rc::default(),
        waits: Rc::default(),
        waiting_ms: Rc::default(),
        longest_ms: Rc::default(),
    };
    let flash = Flash::new(Nor::new());
    let sectors = Sectors::new(ByteFlash(flash.clone()), heater.clone());
    let mut children = Prepared::new(ChildTableJournal::new(sectors, 0, SECTOR_B));
    for round in 1..200 {
        children.store(&table(round)).unwrap();
        children.prepare();
        assert_eq!(found_table(flash.content()), Some(table(round)));
    }
    assert!(heater.erases.get() > 20);
    let longest_ms = heater.longest_ms.get();
    assert!((1..=1_100).contains(&longest_ms), "{longest_ms}");
    assert!(heater.plug.borrow().relay_on());
}
