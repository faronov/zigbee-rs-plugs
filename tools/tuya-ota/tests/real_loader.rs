//! The real loader behind the real bootloader: T0 from the download to the
//! stock firmware running again.
//!
//! Needs `TUYA_DUMP` as in `real_dump.rs`, and `TUYA_LOADER`, the output of
//! `firmware/tuya-return/build.sh`. Without them these tests do nothing.

use tuya_ota::chip::{PinChange, Stop};
use tuya_ota::file::pack;
use tuya_ota::flash::{Flash, Op, PAGE, SECTOR, Torn};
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

    // A supply that stays low: nothing is written.
    let mut weak = handed_over.clone();
    let life = stock::live(&mut weak, 5, 2_700, &mut |_| {});
    assert_eq!(life, Life::Stopped(Stop::Endless));
    assert!(
        weak.ops
            .iter()
            .all(|op| matches!(op, Op::Erase(MARKER) | Op::Program(MARKER, 12)))
    );
    assert!(setup.file.len() < 0x6_8000);
}
