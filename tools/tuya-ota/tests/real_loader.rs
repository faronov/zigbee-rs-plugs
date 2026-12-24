//! The real loader behind the real bootloader: T0 from the download to the
//! stock firmware running again.
//!
//! Needs `TUYA_DUMP` as in `real_dump.rs`, and `TUYA_LOADER`, the output of
//! `firmware/tuya-return/build.sh`. Without them these tests do nothing.

use tuya_ota::chip::{PinChange, Stop};
use tuya_ota::file::pack;
use tuya_ota::flash::{Flash, GIGADEVICE, Op, PAGE, PUYA, SECTOR, Torn, ZBIT};
use tuya_ota::stock::{self, Life};
use tuya_ota::{APP, MARKER};

const SUPPLY_MV: u32 = 3_300;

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
    let life = stock::live(&mut flash, 5, SUPPLY_MV, &mut |chip| {
        pins.extend(&chip.pins)
    });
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
    assert_eq!(
        stock::live(&mut flash, 77, SUPPLY_MV, &mut |_| {}),
        Life::Stock
    );
    assert!(flash.ops.is_empty(), "{:?}", flash.ops);
}

#[test]
fn the_maker_of_the_flash_does_not_matter() {
    let Some(setup) = setup() else { return };
    for maker in [GIGADEVICE, ZBIT, PUYA, [0x12, 0x34]] {
        let mut flash = setup.activated.clone();
        flash.maker = maker;
        let life = stock::live(&mut flash, 5, SUPPLY_MV, &mut |_| {});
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
    let mut handed_over = setup.activated.clone();
    assert_eq!(stock::power_up(&mut handed_over, 5), Stop::RestartInRam);
    handed_over.ops.clear();
    let mut whole = handed_over.clone();
    whole.history = Some(Vec::new());
    stock::live(&mut whole, 5, SUPPLY_MV, &mut |_| {});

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
                let first = stock::live(&mut flash, 5, SUPPLY_MV, &mut |_| {});
                assert_eq!(first, Life::Stopped(Stop::PowerCut));
                assert_eq!(marker(&flash.bytes[at..]), torn);
                flash.cut = None;
                let second = stock::live(&mut flash, 6, SUPPLY_MV, &mut |_| {});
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
    let life = stock::live(&mut flash, 5, SUPPLY_MV, &mut |_| {});
    assert_eq!(life, Life::Stock);
    assert!(is_back(&flash, &setup.dump));
}

/// A reading that stays low, from a wrong calibration for example, must not
/// leave the plug without firmware.
#[test]
fn a_supply_that_reads_low_only_delays() {
    let Some(setup) = setup() else { return };
    let mut flash = setup.activated.clone();
    let life = stock::live(&mut flash, 5, 2_700, &mut |_| {});
    assert_eq!(life, Life::Stock);
    assert!(is_back(&flash, &setup.dump));
}

/// The power fails in every kind of moment, before or in the middle of the
/// operation, and comes back.
#[test]
fn one_power_cut_in_the_loader_never_costs_the_plug() {
    let Some(setup) = setup() else { return };
    // From the first start of the loader on.
    let mut handed_over = setup.activated.clone();
    assert_eq!(stock::power_up(&mut handed_over, 5), Stop::RestartInRam);
    handed_over.ops.clear();
    let mut whole = handed_over.clone();
    assert_eq!(
        stock::live(&mut whole, 5, SUPPLY_MV, &mut |_| {}),
        Life::Stock
    );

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
    let cuts: Vec<(usize, Torn)> = steps
        .iter()
        .flat_map(|step| {
            let order = matches!(
                whole.ops[*step],
                Op::Erase(MARKER..) | Op::Program(MARKER.., _)
            );
            let random = if order { 24 } else { 2 };
            [Torn::NotStarted, Torn::Half, Torn::Zeroed]
                .into_iter()
                .chain((0..random).map(Torn::Random))
                .map(|torn| (*step, torn))
        })
        .collect();
    let workers = std::thread::available_parallelism().map_or(4, usize::from);
    std::thread::scope(|scope| {
        for worker in 0..workers {
            let (cuts, handed_over, dump) = (&cuts, &handed_over, &setup.dump);
            scope.spawn(move || {
                for (index, (step, torn)) in cuts.iter().enumerate() {
                    if index % workers != worker {
                        continue;
                    }
                    let mut flash = handed_over.clone();
                    flash.cut = Some((*step, *torn));
                    let seed = index as u32 * 7 + 1;
                    let first = stock::live(&mut flash, seed, SUPPLY_MV, &mut |_| {});
                    assert_eq!(first, Life::Stopped(Stop::PowerCut));
                    flash.cut = None;
                    let second = stock::live(&mut flash, seed + 1, SUPPLY_MV, &mut |_| {});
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
    let mut handed_over = setup.activated.clone();
    assert_eq!(stock::power_up(&mut handed_over, 5), Stop::RestartInRam);
    handed_over.ops.clear();

    // A damaged copy of the stock image: no write, no pin, just new attempts.
    let mut damaged = handed_over.clone();
    damaged.bytes[0x9_0000] ^= 1;
    let mut pins = 0;
    let life = stock::live(&mut damaged, 5, SUPPLY_MV, &mut |chip| {
        pins += chip.pins.len()
    });
    assert_eq!(life, Life::Stopped(Stop::Endless));
    // The bootloader rewrites its own marker at every start.
    assert!(
        damaged
            .ops
            .iter()
            .all(|op| matches!(op, Op::Erase(MARKER) | Op::Program(MARKER, 12)))
    );
    assert_eq!(pins, 0);

    // An unknown pin configuration: the LED stays alone, stock comes back.
    let mut other = handed_over.clone();
    other.bytes[0xF_8020] ^= 1;
    let mut led = 0;
    let life = stock::live(&mut other, 5, SUPPLY_MV, &mut |chip| {
        led += chip.pins.iter().filter(|pin| pin.touches(1, 4)).count();
    });
    assert_eq!((life, led), (Life::Stock, 0));
    assert!(is_back(&other, &setup.dump));
    assert!(setup.file.len() < 0x6_8000);
}
