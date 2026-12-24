//! The stock code itself, on the file we would send.
//!
//! `TUYA_DUMP=/path/to/dump.bin cargo test -p tuya-ota --release`, with a 1 MiB
//! dump of a plug that runs stock 1.0.14. Without it these tests do nothing.

use tuya_ota::chip::Stop;
use tuya_ota::file::{dummy_image, pack, parse};
use tuya_ota::flash::{Flash, Op, Torn};
use tuya_ota::{APP, MARKER, STAGING, bootloader, stock};

fn dump() -> Option<Vec<u8>> {
    let Some(path) = std::env::var_os("TUYA_DUMP") else {
        println!("SKIPPED: no TUYA_DUMP");
        return None;
    };
    let dump = std::fs::read(path).expect("TUYA_DUMP is readable");
    stock::check_dump(&dump).expect("TUYA_DUMP is a stock dump");
    Some(dump)
}

fn file(dump: &[u8]) -> Vec<u8> {
    pack(
        &dummy_image(0x5234, 7),
        stock::image(dump),
        0x4F,
        stock::VERSION,
    )
    .unwrap()
}

#[test]
fn the_stock_client_takes_the_file_and_its_bootloader_installs_the_loader() {
    let Some(dump) = dump() else { return };
    let file = file(&dump);
    let mut flash = Flash::new(dump.clone());
    // Locked, as the stock firmware leaves it.
    flash.status = 0x1C;
    assert_eq!(stock::download(&mut flash, &file, 0x4F), Stop::Restart);
    assert!(stock::is_staged(&flash, &file));
    assert_eq!(flash.status & 0x1C, 0, "the bootloader needs it unlocked");
    assert_eq!(
        flash.bytes[APP as usize + 8],
        0,
        "the old image is given up"
    );
    assert_eq!(flash.violations(), 0);

    assert_eq!(stock::power_up(&mut flash, 3), Stop::RestartInRam);
    let loader = &parse(&file).unwrap().payload[..0x5234];
    assert_eq!(&flash.bytes[APP as usize..][..loader.len()], loader);
    assert!(
        stock::is_staged(&flash, &file),
        "the stock image is still there"
    );
    assert_eq!(flash.violations(), 0);
}

/// Cut the power in every operation of the activation and of the bootloader,
/// and power up again. The model must agree with the real code each time.
#[test]
fn the_model_agrees_with_the_real_bootloader_at_every_power_cut() {
    let Some(dump) = dump() else { return };
    let mut ready = Flash::new(dump.clone());
    assert_eq!(
        stock::download(&mut ready, &file(&dump), 0x4F),
        Stop::Restart
    );
    ready.ops.clear();
    let mut whole = ready.clone();
    assert_eq!(stock::power_up(&mut whole, 3), Stop::RestartInRam);

    for torn in [Torn::NotStarted, Torn::Half, Torn::Zeroed] {
        for step in 0..whole.ops.len() {
            let mut real = ready.clone();
            real.cut = Some((step, torn));
            assert_eq!(stock::power_up(&mut real, 3), Stop::PowerCut);
            let mut model = ready.clone();
            model.cut = Some((step, torn));
            let _ = bootloader::run(&mut model);
            assert_eq!(real.ops, model.ops, "{step} {torn:?}");
            assert!(real.bytes == model.bytes, "{step} {torn:?}");

            // A copy that is still going after so many pages has no end.
            real.cut = Some((2_000, Torn::NotStarted));
            model.cut = None;
            let after = stock::power_up(&mut real, step as u32 + 9);
            let modelled = bootloader::run(&mut model).unwrap();
            let starts = after == Stop::RestartInRam && real.bytes[APP as usize + 8] == b'K';
            assert_eq!(
                starts,
                modelled == bootloader::Outcome::Starts,
                "{step} {torn:?}: {after:?} {modelled:?}"
            );
        }
    }
}

/// What a cut costs before the loader runs. These windows belong to the stock
/// firmware. The loader cannot close them, only make the last one short.
#[test]
fn the_stock_windows_are_the_ones_the_design_lists() {
    let Some(dump) = dump() else { return };
    let file = file(&dump);
    let mut flash = Flash::new(dump.clone());
    flash.status = 0x1C;
    assert_eq!(stock::download(&mut flash, &file, 0x4F), Stop::Restart);
    let activation = flash
        .ops
        .iter()
        .rposition(|op| matches!(op, Op::Program(at, 1) if *at == STAGING + 8))
        .unwrap();
    let mut lost = Vec::new();
    for step in activation..flash.ops.len() {
        let mut cut = Flash::new(dump.clone());
        cut.status = 0x1C;
        cut.cut = Some((step, Torn::NotStarted));
        assert_eq!(stock::download(&mut cut, &file, 0x4F), Stop::PowerCut);
        cut.cut = None;
        let starts = stock::power_up(&mut cut, 3) == Stop::RestartInRam
            && cut.bytes[APP as usize + 8] == b'K';
        if !starts {
            lost.push(flash.ops[step]);
        }
    }
    // After the old image was given up, until the order to copy is complete.
    assert_eq!(lost, [Op::Erase(MARKER), Op::Program(MARKER, 12)]);
    println!("activation: {:x?}", &flash.ops[activation..]);
}
