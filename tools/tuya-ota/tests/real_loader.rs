//! The real loader behind the real bootloader: T0 from the download to the
//! stock firmware running again.
//!
//! Needs `TUYA_DUMP` as in `real_dump.rs`, and `TUYA_LOADER`, the output of
//! `firmware/tuya-return/build.sh`. Without them these tests do nothing.

use std::cell::Cell;

use tuya_ota::chip::{PinChange, Stop, good};
use tuya_ota::file::pack;
use tuya_ota::flash::{Flash, GIGADEVICE, Op, PAGE, PUYA, PartLock, SECTOR, Torn, ZBIT};
use tuya_ota::stock::{self, Life};
use tuya_ota::{APP, MARKER};

struct Setup {
    dump: Vec<u8>,
    file: Vec<u8>,
    /// After the stock client has staged and activated the file.
    activated: Flash,
}

fn setup() -> Option<Setup> {
    let read = |name| {
        let Some(path) = std::env::var_os(name) else {
            println!("SKIPPED: no {name}");
            return None;
        };
        Some(std::fs::read(path).unwrap())
    };
    let (dump, loader) = (read("TUYA_DUMP")?, read("TUYA_LOADER")?);
    stock::check_dump(&dump).unwrap();
    let file = pack(&loader, stock::image(&dump), 0x4F, stock::VERSION).unwrap();
    let mut activated = Flash::new(dump.clone());
    activated.status = 0x1C;
    assert_eq!(stock::download(&mut activated, &file, 0x4F), Stop::Restart);
    activated.ops.clear();
    Some(Setup {
        dump,
        file,
        activated,
    })
}

fn is_back(flash: &Flash, dump: &[u8]) -> bool {
    let stock = stock::image(dump);
    flash.bytes[APP as usize..][..stock.len()] == *stock
}

/// The bootloader has installed the loader and is about to start it.
fn hand_over(setup: &Setup) -> Flash {
    let mut flash = setup.activated.clone();
    assert_eq!(stock::power_up(&mut flash, 5), Stop::RestartInRam);
    flash.ops.clear();
    flash
}

/// What the bootloader writes at every start, whatever image it starts.
fn is_bootloaders(op: &Op) -> bool {
    matches!(op, Op::Erase(MARKER) | Op::Program(MARKER, 12))
}

/// Everything outside the application, the staging area and the marker.
fn is_untouched(flash: &Flash, dump: &[u8]) -> bool {
    flash.violations() == 0
        && flash.bytes[..APP as usize] == dump[..APP as usize]
        && flash.bytes[0xD_8000..MARKER as usize] == dump[0xD_8000..MARKER as usize]
        && flash.bytes[MARKER as usize + SECTOR..] == dump[MARKER as usize + SECTOR..]
}

#[test]
fn the_stock_firmware_comes_back_by_itself() {
    let Some(setup) = setup() else { return };
    let mut flash = setup.activated.clone();
    let mut pins: Vec<PinChange> = Vec::new();
    let life = stock::live(&mut flash, 5, &good, &mut |chip| pins.extend(&chip.pins));
    assert_eq!(life, Life::Stock);
    assert!(is_back(&flash, &setup.dump));
    assert!(is_untouched(&flash, &setup.dump));
    assert_eq!(flash.status & 0x1C, 0x1C, "locked again");

    // Only the LED (PB4) and the supply pin (PC5) were ever touched.
    for pin in &pins {
        for (port, bits) in [(0, 0xFF), (1, !0x10u8), (2, !0x20), (3, 0xFF), (4, 0xFF)] {
            for bit in (0..8).filter(|bit| bits & 1 << bit != 0) {
                assert!(!pin.touches(port, bit), "{pin:x?} port {port} bit {bit}");
            }
        }
    }
    let blinks = pins.iter().filter(|pin| pin.register == 0x58B).count();
    assert!((40..=44).contains(&blinks), "{blinks}");

    // A second cold start changes nothing: the order to copy is gone.
    flash.ops.clear();
    assert_eq!(stock::live(&mut flash, 77, &good, &mut |_| {}), Life::Stock);
    assert!(flash.ops.is_empty(), "{:?}", flash.ops);
}

#[test]
fn the_id_of_the_flash_maker_does_not_matter() {
    let Some(setup) = setup() else { return };
    for maker in [GIGADEVICE, ZBIT, PUYA, [0x12, 0x34]] {
        let mut flash = setup.activated.clone();
        flash.maker = maker;
        let life = stock::live(&mut flash, 5, &good, &mut |_| {});
        assert_eq!(life, Life::Stock, "{maker:x?}");
        assert!(is_back(&flash, &setup.dump) && is_untouched(&flash, &setup.dump));
    }
}

/// Every half-written marker that would pass for a valid one: the first word is
/// the sum of the second and the state byte. `old` and `new` are the marker
/// before and after one write; each bit can be either.
fn forgeries(old: [u8; 12], new: [u8; 12]) -> Vec<[u8; 12]> {
    let word = |bytes: &[u8; 12], at: usize| {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    };
    let mut found = Vec::new();
    for state in 0..=u8::MAX {
        // One of the two words is written at a time, or none.
        let by_sum = word(&old, 0).wrapping_sub(state.into());
        let by_source = word(&old, 4).wrapping_add(state.into());
        for (sum, source) in [(word(&old, 0), by_sum), (by_source, word(&old, 4))] {
            let mut torn = old;
            torn[..4].copy_from_slice(&sum.to_le_bytes());
            torn[4..8].copy_from_slice(&source.to_le_bytes());
            torn[8] = state;
            let possible = (0..12).all(|at| (torn[at] ^ old[at]) & (torn[at] ^ new[at]) == 0);
            if possible && torn != old && torn != new {
                found.push(torn);
            }
        }
    }
    found
}

#[test]
fn a_dangerous_half_written_marker_is_recognized() {
    // Source and state in one write: a torn one is the sum already.
    let erased = [0xFF; 12];
    let mut order = erased;
    order[4..].copy_from_slice(&[0, 0xC0, 8, 0, 1, 0, 0, 0]);
    let found = forgeries(erased, order);
    assert!(
        found
            .iter()
            .any(|torn| torn[4..9] == [0xFE, 0xFF, 0xFF, 0xFF, 1])
    );
    assert!(
        found
            .iter()
            .any(|torn| torn[4..9] == [0xFC, 0xFF, 0xFF, 0xFF, 3])
    );
}

/// The loader writes its order so that no interrupted write gives an order that
/// nobody meant.
#[test]
fn no_half_written_marker_costs_the_plug() {
    let Some(setup) = setup() else { return };
    let handed_over = hand_over(&setup);
    let mut whole = handed_over.clone();
    whole.history = Some(Vec::new());
    stock::live(&mut whole, 5, &good, &mut |_| {});

    let at = MARKER as usize;
    let marker = |bytes: &[u8]| -> [u8; 12] { bytes[..12].try_into().unwrap() };
    let mut old = marker(&handed_over.bytes[at..]);
    let (mut writes, mut dangerous) = (0, 0);
    for (step, (start, bytes)) in whole.history.unwrap().iter().enumerate() {
        if *start != at {
            continue;
        }
        let new = marker(bytes);
        if let Op::Program(first, length) = whole.ops[step] {
            writes += 1;
            for torn in forgeries(old, new) {
                let mut reads = [0xFF; 12];
                let skipped = first as usize - at;
                reads[..length].copy_from_slice(&torn[skipped..skipped + length]);
                let mut flash = handed_over.clone();
                flash.cut = Some((step, Torn::Reads(reads)));
                let first = stock::live(&mut flash, 5, &good, &mut |_| {});
                assert_eq!(first, Life::Stopped(Stop::PowerCut));
                assert_eq!(marker(&flash.bytes[at..]), torn);
                flash.cut = None;
                let second = stock::live(&mut flash, 6, &good, &mut |_| {});
                assert_eq!(second, Life::Stock, "step {step}: {torn:x?}");
                assert!(is_back(&flash, &setup.dump) && is_untouched(&flash, &setup.dump));
                // In state 4 the bootloader only starts the image that is there.
                dangerous += u32::from((1..=3).contains(&torn[8]));
            }
        }
        old = new;
    }
    println!("{writes} writes to the marker");
    assert_eq!(dangerous, 0);
}

#[test]
fn a_page_that_fails_at_first_is_written_again() {
    let Some(setup) = setup() else { return };
    let mut flash = setup.activated.clone();
    flash.failing = Some((0x5_2A00, 3));
    let life = stock::live(&mut flash, 5, &good, &mut |_| {});
    assert_eq!(life, Life::Stock);
    assert!(is_back(&flash, &setup.dump));
}

/// Lives through a supply that is `bad` from the operation `from` on, for
/// `samples` readings. Returns the end, and how often the chip started.
fn with_supply(
    flash: &mut Flash,
    from: usize,
    samples: usize,
    bad: &dyn Fn(usize) -> [u32; 2],
) -> (Life, usize) {
    let (seen, starts) = (Cell::new(0), Cell::new(0));
    let supply = |operations: usize| {
        if operations < from || seen.get() == samples {
            return good(operations);
        }
        seen.set(seen.get() + 1);
        bad(seen.get())
    };
    let life = stock::live(flash, 5, &supply, &mut |_| starts.set(starts.get() + 1));
    (life, starts.get())
}

const LOW: [u32; 2] = [2_700; 2];
const UNSTEADY: [u32; 2] = [2_900, 3_500];
/// No conversion: the buffer keeps its zeros.
const NO_READING: [u32; 2] = [0; 2];

/// From the first bad reading on nothing is written, and the chip is not
/// restarted either: the bootloader would copy, whatever the supply.
#[test]
fn nothing_is_written_while_the_supply_is_bad() {
    let Some(setup) = setup() else { return };
    let handed_over = hand_over(&setup);
    let mut whole = handed_over.clone();
    whole.status = 0x1C;
    let first = {
        let mut probe = whole.clone();
        let life = stock::live(&mut probe, 5, &good, &mut |_| {});
        assert_eq!(life, Life::Stock);
        whole = probe;
        whole.ops.iter().take_while(|op| is_bootloaders(op)).count()
    };
    let last = whole.ops.len() - 1;
    assert_eq!(whole.ops[first], Op::Status(0), "unlocks first");
    assert_eq!(whole.ops[last], Op::Status(0x1C), "locks last");
    let erases = |op: &Op| matches!(op, Op::Erase(at) if *at < MARKER);
    let erase = whole.ops.iter().position(erases).unwrap();
    // Unlock, each step of the order, first and later sectors, first and later
    // pages, and the end.
    let mut moments: Vec<usize> = (first..=erase + 1).collect();
    moments.extend([erase + 40, erase + 76, erase + 77, erase + 700]);
    moments.extend([last - 2, last - 1, last]);
    let flapping = |sample: usize| if sample % 40 == 1 { LOW } else { [3_300; 2] };
    let kinds: [&(dyn Fn(usize) -> [u32; 2] + Sync); 4] =
        [&|_| LOW, &|_| UNSTEADY, &|_| NO_READING, &flapping];
    std::thread::scope(|scope| {
        for moment in moments {
            for (index, bad) in kinds.into_iter().enumerate() {
                let (handed_over, dump) = (&handed_over, &setup.dump);
                scope.spawn(move || {
                    let mut flash = handed_over.clone();
                    flash.status = 0x1C;
                    let (life, starts) = with_supply(&mut flash, moment, usize::MAX, bad);
                    assert_eq!(life, Life::Stopped(Stop::Endless), "{moment} {index}");
                    assert_eq!((flash.ops.len(), starts), (moment, 1), "{moment} {index}");
                    assert!(is_untouched(&flash, dump));

                    // A power cut while it waits, and good power afterwards.
                    let life = stock::live(&mut flash, 6, &good, &mut |_| {});
                    assert_eq!(life, Life::Stock, "{moment} {index}");
                    assert!(is_back(&flash, dump) && is_untouched(&flash, dump));

                    // The supply gets better while it waits.
                    let mut flash = handed_over.clone();
                    flash.status = 0x1C;
                    let (life, starts) = with_supply(&mut flash, moment, 5_000, bad);
                    // One start of the loader, one of stock.
                    assert_eq!((life, starts), (Life::Stock, 2), "{moment} {index}");
                    assert!(is_back(&flash, dump) && is_untouched(&flash, dump));
                    assert_eq!(flash.status & 0x1C, 0x1C);
                });
            }
        }
    });
}

/// The write lock does not open, or only after some attempts, or not whole.
#[test]
fn a_lock_that_does_not_open_stops_everything() {
    let Some(setup) = setup() else { return };
    let mut handed_over = hand_over(&setup);
    // The other bits of the register belong to somebody else.
    handed_over.status = 0xFC;
    for part_lock in [PartLock::All, PartLock::End, PartLock::Start] {
        handed_over.part_lock = part_lock;
        for refused in [0, 1, 4] {
            let mut flash = handed_over.clone();
            flash.refused = refused;
            let life = stock::live(&mut flash, 5, &good, &mut |_| {});
            assert_eq!(life, Life::Stock);
            assert!(is_back(&flash, &setup.dump) && is_untouched(&flash, &setup.dump));
            assert_eq!(flash.status, 0xFC);
        }
        for lock in [0x04, 0x10, 0x1C] {
            let mut flash = handed_over.clone();
            flash.status = 0xE0 | lock;
            let before = flash.bytes.clone();
            flash.refused = usize::MAX;
            let mut starts = 0;
            let life = stock::live(&mut flash, 5, &good, &mut |_| starts += 1);
            assert_eq!((life, starts), (Life::Stopped(Stop::Endless), 1));
            let own = flash.ops.iter().filter(|op| !is_bootloaders(op));
            assert_eq!(own.copied().collect::<Vec<_>>(), [Op::Status(0xE0); 5]);
            let marker = MARKER as usize;
            assert_eq!(flash.bytes[..marker], before[..marker]);
            assert_eq!(flash.bytes[marker + SECTOR..], before[marker + SECTOR..]);
        }
    }
}

/// The power fails in every kind of moment, before or in the middle of the
/// operation, and comes back.
#[test]
fn one_power_cut_in_the_loader_never_costs_the_plug() {
    let Some(setup) = setup() else { return };
    // From the first start of the loader on. Stock leaves the flash unlocked;
    // locked, the loader has one more step.
    let mut handed_over = hand_over(&setup);
    handed_over.status = 0x1C;
    let mut whole = handed_over.clone();
    assert_eq!(stock::live(&mut whole, 5, &good, &mut |_| {}), Life::Stock);

    // Every order and status operation, and some of the sectors and pages.
    // `ALL_CUTS` takes them all, which needs half an hour.
    let all = std::env::var_os("ALL_CUTS").is_some();
    let steps: Vec<usize> = (0..whole.ops.len())
        .filter(|step| match whole.ops[*step] {
            _ if all => true,
            Op::Program(at, _) if at < MARKER => (at as usize / PAGE).is_multiple_of(101),
            Op::Erase(at) if at < MARKER => (at as usize / SECTOR).is_multiple_of(9),
            _ => true,
        })
        .chain([whole.ops.len() - 4])
        .collect();
    let cuts: Vec<(usize, Torn, PartLock)> = steps
        .iter()
        .flat_map(|step| {
            let order = matches!(
                whole.ops[*step],
                Op::Erase(MARKER..) | Op::Program(MARKER.., _)
            );
            let status = matches!(whole.ops[*step], Op::Status(_));
            let random = if order || status { 24 } else { 2 };
            // What a half-set lock protects matters only if there is one.
            let part_locks: &[PartLock] = if status {
                &[PartLock::All, PartLock::End, PartLock::Start]
            } else {
                &[PartLock::All]
            };
            let torn = [Torn::NotStarted, Torn::Half, Torn::Zeroed]
                .into_iter()
                .chain((0..random).map(Torn::Random));
            torn.flat_map(move |torn| part_locks.iter().map(move |lock| (*step, torn, *lock)))
        })
        .collect();
    let workers = std::thread::available_parallelism().map_or(4, usize::from);
    std::thread::scope(|scope| {
        for worker in 0..workers {
            let (cuts, handed_over, dump) = (&cuts, &handed_over, &setup.dump);
            scope.spawn(move || {
                for (index, (step, torn, part_lock)) in cuts.iter().enumerate() {
                    if index % workers != worker {
                        continue;
                    }
                    let mut flash = handed_over.clone();
                    flash.cut = Some((*step, *torn));
                    flash.part_lock = *part_lock;
                    let seed = index as u32 * 7 + 1;
                    let first = stock::live(&mut flash, seed, &good, &mut |_| {});
                    assert_eq!(first, Life::Stopped(Stop::PowerCut));
                    flash.cut = None;
                    let second = stock::live(&mut flash, seed + 1, &good, &mut |_| {});
                    assert_eq!(second, Life::Stock, "step {step} {torn:?}");
                    assert!(is_back(&flash, dump), "step {step} {torn:?}");
                    assert!(is_untouched(&flash, dump), "step {step} {torn:?}");
                }
            });
        }
    });
    println!("{} cuts, {} operations", cuts.len(), whole.ops.len());
}

#[test]
fn nothing_is_written_on_a_plug_that_is_not_the_known_one() {
    let Some(setup) = setup() else { return };
    let handed_over = hand_over(&setup);

    // A damaged copy of the stock image, another bootloader, a smaller flash: no
    // write, no pin, and no restart, at which the bootloader rewrites its marker.
    let mut damaged = handed_over.clone();
    damaged.bytes[0x9_0000] ^= 1;
    let mut bootloader = handed_over.clone();
    bootloader.bytes[0x6A0B] ^= 1;
    let mut small = handed_over.clone();
    small.capacity = 0x13;
    for mut flash in [damaged, bootloader, small] {
        let (mut pins, mut starts) = (0, 0);
        let life = stock::live(&mut flash, 5, &good, &mut |chip| {
            pins += chip.pins.len();
            starts += 1;
        });
        assert_eq!(life, Life::Stopped(Stop::Endless));
        assert_eq!((pins, starts), (0, 1));
        assert!(flash.ops.iter().all(is_bootloaders));
    }

    // An unknown pin configuration: the LED stays alone, stock comes back.
    let mut other = handed_over.clone();
    other.bytes[0xF_8020] ^= 1;
    let mut led = 0;
    let life = stock::live(&mut other, 5, &good, &mut |chip| {
        led += chip.pins.iter().filter(|pin| pin.touches(1, 4)).count();
    });
    assert_eq!((life, led), (Life::Stock, 0));
    assert!(is_back(&other, &setup.dump));
    assert!(setup.file.len() < 0x6_8000);
}
