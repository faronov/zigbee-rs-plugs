//! What can be tested without a stock dump: the file, the flash, and the model
//! of the bootloader.

use tuya_ota::bootloader::{self, Outcome};
use tuya_ota::file::{
    MAX_FILE, OVERHEAD, RETURN_OFFSET, check_first, check_loader, dummy_image, dummy_stock_image,
    pack, parse, tuya_crc,
};
use tuya_ota::flash::{Flash, Op, PAGE, PowerCut, SECTOR, SIZE, Torn};
use tuya_ota::place::{Place, locate};
use tuya_ota::{APP, MARKER, STAGING};

const LOADER: usize = 0x1600;
const STOCK: usize = 0x4_BA84;

fn file() -> Vec<u8> {
    pack(
        &dummy_image(LOADER, 1),
        &dummy_stock_image(STOCK, 2),
        0x4F,
        0x4E,
    )
    .unwrap()
}

/// A plug with `file` staged and the order to install it.
fn ordered(file: &[u8]) -> Flash {
    let mut bytes = vec![0xFF; SIZE];
    bytes[..APP as usize].copy_from_slice(&dummy_image(APP as usize, 3));
    bytes[APP as usize..][..STOCK].copy_from_slice(&dummy_stock_image(STOCK, 2));
    let payload = &file[OVERHEAD..];
    bytes[STAGING as usize..][..payload.len()].copy_from_slice(payload);
    for (at, word) in [(0, STAGING + 1), (4, STAGING), (8, 1)] {
        bytes[MARKER as usize + at..][..4].copy_from_slice(&word.to_le_bytes());
    }
    Flash::new(bytes)
}

fn installed(flash: &Flash, file: &[u8]) -> bool {
    flash.bytes[APP as usize..][..LOADER] == file[OVERHEAD..][..LOADER]
}

#[test]
fn a_file_carries_the_loader_and_the_way_back() {
    let file = file();
    let parsed = parse(&file).unwrap();
    assert_eq!((parsed.version, parsed.first_image), (0x4F, LOADER));
    assert_eq!(
        parsed.payload[RETURN_OFFSET..][..STOCK],
        dummy_stock_image(STOCK, 2)
    );
    // Staged, it ends below the stock network records.
    assert!(STAGING as usize + parsed.payload.len() <= 0xD_8000);
}

#[test]
fn a_file_the_plug_would_refuse_is_not_made() {
    let (loader, stock) = (dummy_image(LOADER, 1), dummy_stock_image(STOCK, 2));
    let refused =
        |loader: &[u8], stock: &[u8], version| pack(loader, stock, version, 0x4E).is_err();
    assert!(!refused(&loader, &stock, 0x4F));
    assert!(refused(&loader, &stock, 0x4E), "its own version");
    assert!(refused(&dummy_image(RETURN_OFFSET + 1, 1), &stock, 0x4F));
    assert!(refused(&loader[..LOADER - 1], &stock, 0x4F), "cut short");
    assert!(refused(&loader, &stock[..STOCK - 1], 0x4F), "cut short");
    assert!(refused(&loader, &dummy_image(STOCK, 2), 0x4F), "no CRC");
    let mut damaged = stock.clone();
    damaged[STOCK / 2] ^= 1;
    assert!(refused(&loader, &damaged, 0x4F));
    let too_long = MAX_FILE - OVERHEAD - RETURN_OFFSET;
    assert!(refused(&loader, &dummy_stock_image(too_long, 2), 0x4F));
}

/// A file that the stock client would take, but with other images in it.
#[test]
fn only_the_rehearsed_images_make_a_first_file() {
    parse(&file()).unwrap();
    assert!(check_first(&file()).is_err());
    assert!(check_loader(&dummy_image(LOADER, 1)).is_err());
    assert!(check_loader(&[]).is_err());
}

#[test]
fn every_changed_byte_that_matters_is_found() {
    let file = file();
    // The header string (20 to 51) and the stack version are free.
    for at in (0..20).chain(52..OVERHEAD + 0x40).chain([file.len() - 1]) {
        if (4..6).contains(&at) || (14..20).contains(&at) {
            continue;
        }
        let mut changed = file.clone();
        changed[at] ^= 1;
        assert!(parse(&changed).is_err(), "byte {at}");
    }
    assert!(parse(&file[..file.len() - 1]).is_err());
}

#[test]
fn the_crc_is_not_inverted_at_the_end() {
    assert_eq!(tuya_crc(b"123456789"), !0xCBF4_3926);
}

#[test]
fn a_locked_flash_ignores_writes() {
    let file = file();
    let mut flash = ordered(&file);
    let before = flash.bytes.clone();
    flash.status = 0x1C;
    flash.erase(APP).unwrap();
    flash.program(STAGING, &[0; 16]).unwrap();
    assert_eq!(flash.bytes, before);
    // The bootloader never unlocks it, so nothing gets installed.
    assert_eq!(bootloader::run(&mut flash), Ok(Outcome::Starts));
    assert!(!installed(&flash, &file));
}

#[test]
fn the_bootloader_installs_once() {
    let file = file();
    let mut flash = ordered(&file);
    assert_eq!(bootloader::run(&mut flash), Ok(Outcome::Starts));
    assert!(installed(&flash, &file));
    assert_eq!(flash.violations(), 0);
    let after = flash.bytes.clone();
    assert_eq!(bootloader::run(&mut flash), Ok(Outcome::Starts));
    assert_eq!(flash.bytes, after);
}

#[test]
fn a_state_is_found_on_the_way() {
    let file = file();
    let start = ordered(&file);
    let mut course = start.clone();
    course.history = Some(Vec::new());
    bootloader::run(&mut course).unwrap();
    let areas = [0..APP as usize, APP as usize..SIZE];
    let find = |flash: &Flash| locate(&start.bytes, &course, &flash.bytes, &areas);
    for step in 0..course.ops.len() {
        for torn in [Torn::NotStarted, Torn::Half, Torn::Zeroed, Torn::Random(7)] {
            let mut flash = start.clone();
            flash.cut = Some((step, torn));
            bootloader::run(&mut flash).unwrap_err();
            match find(&flash) {
                Place::Between(first, last) => {
                    let all = first..=last;
                    assert!(all.contains(&step) || all.contains(&(step + 1)), "{step}");
                }
                Place::Inside(index, _) => {
                    // A half-written marker can look like a half-erased one.
                    assert!(
                        (step.saturating_sub(1)..=step).contains(&index),
                        "{step}: {index}"
                    );
                    assert_ne!(torn, Torn::NotStarted);
                }
                Place::Nowhere => panic!("{step} {torn:?}"),
            }
        }
    }
    let mut foreign = start.clone();
    foreign.bytes[0] ^= 1;
    assert_eq!(find(&foreign), Place::Nowhere);
}

/// The reason why the loader keeps its own way back until the copy is
/// verified: the bootloader only survives a cut while it erases.
#[test]
fn a_cut_while_the_bootloader_copies_is_fatal() {
    let file = file();
    let start = ordered(&file);
    let mut whole = start.clone();
    bootloader::run(&mut whole).unwrap();
    let marker = whole
        .ops
        .iter()
        .position(|op| *op == Op::Erase(MARKER))
        .unwrap();
    assert_eq!(marker, LOADER.div_ceil(SECTOR));
    let pages = LOADER.div_ceil(PAGE);

    let after_cut = |operation| {
        let mut flash = start.clone();
        flash.cut = Some((operation, Torn::NotStarted));
        assert_eq!(bootloader::run(&mut flash), Err(PowerCut));
        flash.cut = None;
        let outcome = bootloader::run(&mut flash).unwrap();
        (outcome, installed(&flash, &file))
    };
    for operation in 0..=marker {
        assert_eq!(after_cut(operation), (Outcome::Starts, true), "{operation}");
    }
    // From the first page on; the marker holds state 3 by then.
    for operation in marker + 2..marker + 2 + pages {
        assert_eq!(after_cut(operation).0, Outcome::RunsAway, "{operation}");
    }
}
