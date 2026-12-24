//! The stored state under power cuts and damage.

mod common;

use common::{Flash, Glitch, Nor, SECTOR};
use zigbee_plug_controller::{PlugState, StartUp, StateLog, StorageError, StoredRelay};
use zigbee_plug_core::Fault;

const SLOTS: u64 = (SECTOR / 32) as u64;

/// A state that can be told apart by its energy.
fn state(energy_uwh: u64) -> PlugState {
    PlugState {
        relay: StoredRelay::Closed,
        energy_uwh,
        ..PlugState::NEW
    }
}

fn open(nor: Nor) -> (StateLog<Flash>, Flash) {
    let flash = Flash::new(nor);
    (StateLog::open(flash.clone()).unwrap(), flash)
}

/// Flash after storing `state(1)` up to `state(last)`.
fn stored(last: u64) -> Nor {
    let (mut log, flash) = open(Nor::new());
    for energy in 1..=last {
        store(&mut log, state(energy)).unwrap();
    }
    flash.content()
}

/// Store as the plug does: with room made at a good time before.
fn store(log: &mut StateLog<Flash>, state: PlugState) -> Result<(), StorageError> {
    if log.store(state)? {
        return Ok(());
    }
    log.make_room()?;
    assert!(log.store(state)?);
    Ok(())
}

fn found_in(nor: Nor) -> PlugState {
    *open(nor).0.state()
}

/// Byte offset of the slot that `stored(last)` wrote last.
fn newest(last: u64) -> usize {
    ((last - 1) % (2 * SLOTS)) as usize * 32
}

#[test]
fn a_new_plug_is_off_and_every_field_comes_back() {
    let (log, _) = open(Nor::new());
    assert_eq!(*log.state(), PlugState::NEW);
    assert!(!log.is_written());

    for full in [
        PlugState {
            relay: StoredRelay::Unsettled,
            fault: Some(Fault::OverPower),
            watchdog_resets: 2,
            start_up: StartUp::Toggle,
            energy_uwh: 1_234_567_890_123,
        },
        PlugState {
            relay: StoredRelay::Open,
            start_up: StartUp::On,
            ..PlugState::NEW
        },
    ] {
        let (mut log, flash) = open(Nor::new());
        store(&mut log, full).unwrap();
        assert_eq!(found_in(flash.content()), full);
    }
}

#[test]
fn the_newest_of_many_records_wins() {
    for last in [1, 2, SLOTS - 1, SLOTS, SLOTS + 1, 2 * SLOTS + 1, 5 * SLOTS] {
        assert_eq!(found_in(stored(last)), state(last));
    }
}

/// A cut leaves the old state or the new one, never an older or a mixed one,
/// and the next store works. This includes the change of sectors.
#[test]
fn a_power_cut_during_a_store_keeps_the_old_state_or_the_new_one() {
    for last in [1, 2, SLOTS, SLOTS + 5, 2 * SLOTS] {
        let start = stored(last);
        for steps in 0.. {
            let (mut log, flash) = open(start.clone());
            flash.cut_after(steps);
            let done = store(&mut log, state(last + 1)).is_ok();
            let found = found_in(flash.content());
            assert!(found == state(last) || found == state(last + 1), "{steps}");

            let (mut log, flash) = open(flash.content());
            store(&mut log, state(77)).unwrap();
            assert_eq!(found_in(flash.content()), state(77));
            if done {
                break;
            }
        }
    }
}

/// A withdrawal holds from its first cleared bit on, whatever is stored later
/// and wherever that store is cut.
#[test]
fn a_withdrawal_survives_every_cut_of_itself_and_of_the_next_store() {
    for last in [3, SLOTS] {
        let start = stored(last);
        for steps in 0.. {
            let (mut log, flash) = open(start.clone());
            flash.cut_after(steps);
            let done = log.inhibit(Fault::MeterSilent).is_ok()
                && store(
                    &mut log,
                    PlugState {
                        relay: StoredRelay::Open,
                        fault: Some(Fault::MeterSilent),
                        ..state(last)
                    },
                )
                .is_ok();
            let found = found_in(flash.content());
            if steps == 0 {
                assert_eq!(found, state(last));
            } else {
                assert!(found.fault.is_some(), "{steps}");
                assert_ne!(found.relay, StoredRelay::Closed);
            }
            if done {
                break;
            }
        }
    }

    let (mut log, flash) = open(stored(3));
    log.withdraw_relay().unwrap();
    let found = found_in(flash.content());
    assert_eq!((found.relay, found.fault), (StoredRelay::Unsettled, None));
    // A fault can still follow.
    log.inhibit(Fault::OverCurrent).unwrap();
    assert_eq!(found_in(flash.content()).fault, Some(Fault::OverCurrent));
}

/// The flash fails for a while, at any call and in any way, during a store and
/// the withdrawal after it. The caller repeats until it is told that all is
/// well; then it is. The flash model panics if a word is programmed twice.
#[test]
fn a_withdrawal_reaches_the_record_that_the_next_start_reads() {
    let glitches = [Glitch::Unreadable, Glitch::Refused]
        .into_iter()
        .chain((0..100).map(Glitch::Partial));
    for glitch in glitches {
        for last in [3, SLOTS] {
            let start = stored(last);
            for (skip, count) in (0..12).flat_map(|skip| [1, 2, 3, 9].map(|count| (skip, count))) {
                for fault in [None, Some(Fault::MeterSilent)] {
                    let (mut log, flash) = open(start.clone());
                    flash.go_wrong(glitch, skip, count);
                    let _ = store(&mut log, state(last + 1));
                    let mut withdraw = || match fault {
                        Some(fault) => log.inhibit(fault),
                        None => log.withdraw_relay(),
                    };
                    assert!((0..=count).any(|_| withdraw().is_ok()));
                    let found = found_in(flash.content());
                    assert_eq!(found.relay, StoredRelay::Unsettled);
                    assert_eq!(found.fault.is_some(), fault.is_some());
                    assert!(found.energy_uwh == last || found.energy_uwh == last + 1);

                    // Records still work, and no older one comes back.
                    flash.recover();
                    store(&mut log, state(77)).unwrap();
                    assert_eq!(found_in(flash.content()), state(77));
                }
            }
        }
    }
}

#[test]
fn a_lost_newest_record_is_a_fault_and_never_an_older_state() {
    for last in [2, SLOTS, SLOTS + 1] {
        for index in 0..20 {
            let mut damaged = stored(last);
            damaged.bytes[newest(last) + index] ^= 0x10;
            let found = found_in(damaged.clone());
            assert_eq!(found.fault, Some(Fault::Storage), "{last} {index}");
            assert_ne!(found.relay, StoredRelay::Closed);
            assert_eq!(found.start_up, StartUp::Off);

            // It stays one through a cut of the store that replaces it.
            for steps in 0.. {
                let (mut log, flash) = open(damaged.clone());
                flash.cut_after(steps);
                let recovered = PlugState {
                    relay: StoredRelay::Open,
                    ..*log.state()
                };
                let done = store(&mut log, recovered).is_ok();
                assert_eq!(found_in(flash.content()).fault, Some(Fault::Storage));
                if done {
                    break;
                }
            }
        }
    }
}

/// A cut between a new record and the mark on the old one is completed at the
/// next start, so a later loss is still noticed.
#[test]
fn opening_finishes_an_interrupted_store() {
    let mut cut = stored(2);
    cut.bytes[20..24].fill(0xFF);
    cut.programmed[20..24].fill(false);
    let (log, flash) = open(cut);
    assert_eq!(*log.state(), state(2));
    let mut damaged = flash.content();
    damaged.bytes[newest(2) + 8] ^= 0x01;
    assert_eq!(found_in(damaged).fault, Some(Fault::Storage));
}

#[test]
fn unknown_values_are_the_safe_ones() {
    let mut flash = Nor::new();
    let mut record = [0u8; 20];
    record[0] = 1;
    record[4] = 9; // relay
    record[5] = 200; // fault
    record[7] = 0x33; // start-up
    let crc = zigbee_plug_core::crc32(&record[..16]);
    record[16..].copy_from_slice(&crc.to_le_bytes());
    flash.bytes[..20].copy_from_slice(&record);
    let found = found_in(flash);
    assert_eq!(found.relay, StoredRelay::Unsettled);
    assert_eq!(found.fault, Some(Fault::Storage));
    assert_eq!(found.start_up, StartUp::Off);
}

/// A ring of eight sectors, over several rounds: the newest record wins at every
/// fill level, each sector takes its share of the erases, and a cut at the
/// change of sectors leaves the old state or the new one.
#[test]
fn a_ring_of_eight_sectors_wears_evenly_and_never_goes_back() {
    let (mut log, flash) = open(Nor::with_sectors(8));
    for last in 1..=26 * SLOTS {
        store(&mut log, state(last)).unwrap();
        if last % 37 == 0 || last % SLOTS < 2 {
            assert_eq!(found_in(flash.content()), state(last));
        }
    }
    assert_eq!(flash.content().wear, [4, 4, 3, 3, 3, 3, 3, 3]);

    for full in [1, 7, 8, 9, 16] {
        let (mut log, flash) = open(Nor::with_sectors(8));
        for energy in 1..=full * SLOTS {
            store(&mut log, state(energy)).unwrap();
        }
        let start = flash.content();
        for steps in 0.. {
            let (mut log, flash) = open(start.clone());
            flash.cut_after(steps);
            let done = store(&mut log, state(full * SLOTS + 1)).is_ok();
            let found = found_in(flash.content());
            assert!(found == state(full * SLOTS) || found == state(full * SLOTS + 1));
            if done {
                break;
            }
        }
    }
}
