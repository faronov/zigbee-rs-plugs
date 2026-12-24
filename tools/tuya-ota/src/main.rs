//! Command line of the packer; see `README.md`.

use std::path::Path;
use std::process::ExitCode;

use tuya_ota::chip::Stop;
use tuya_ota::flash::{self, Flash};
use tuya_ota::place::{self, Place};
use tuya_ota::{APP, MARKER, file, stock};

/// The whole flash locked. Stock leaves the end open for its own records.
const LOCKED: u8 = 0x1C;

const USAGE: &str = "usage:
  tuya-ota pack <loader.bin> <stock.bin> <out.ota>
      The first file for a plug with stock 1.0.14: the loader, and the stock
      image that it brings back. Takes only the rehearsed loader and 1.0.14.
  tuya-ota check <file.ota>
      Whether it is that file, whole.
  tuya-ota check-loader <loader.bin>
      Whether it is the rehearsed loader.
  tuya-ota simulate <dump.bin> <file.ota> <staged.bin> <out.bin>
      The flash after stock has staged the file and ordered its installation,
      and the flash after stock is running again.
  tuya-ota continue <flash.bin> <out.bin>
      The flash after the plug got its power back in this state.
  tuya-ota locate <staged.bin> <actual.bin>
      Which operation a plug had reached when it lost its power on that way.
      Only the application and the marker count.
Nothing here sends or flashes anything.";

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| format!("{path}: {error}"))
}

/// Never over an existing file.
fn write(path: &str, bytes: &[u8]) -> Result<(), String> {
    if Path::new(path).exists() {
        return Err(format!("{path} exists"));
    }
    std::fs::write(path, bytes).map_err(|error| format!("{path}: {error}"))?;
    println!("{path}: {} B", bytes.len());
    Ok(())
}

fn run(arguments: &[&str]) -> Result<(), String> {
    match arguments {
        ["pack", loader, stock, out] => {
            let (loader, image) = (read(loader)?, read(stock)?);
            let file = file::pack(&loader, &image, file::FIRST_VERSION, stock::VERSION)?;
            file::check_first(&file)?;
            write(out, &file)
        }
        ["check", path] => {
            file::check_first(&read(path)?)?;
            println!("{path}: the first file");
            Ok(())
        }
        ["check-loader", path] => {
            file::check_loader(&read(path)?)?;
            println!("{path}: the rehearsed loader");
            Ok(())
        }
        ["simulate", dump, path, staged, out] => {
            let (dump, file) = (read(dump)?, read(path)?);
            stock::check_dump(&dump)?;
            let version = file::parse(&file)?.version;
            let mut flash = Flash::new(dump);
            flash.status = LOCKED;
            let stop = stock::download(&mut flash, &file, version);
            if stop != Stop::Restart {
                return Err(format!("stock does not take the file: {stop:?}"));
            }
            write(staged, &flash.bytes)?;
            write(out, &place::course(&flash.bytes)?.bytes)
        }
        ["continue", flash, out] => write(out, &place::course(&read(flash)?)?.bytes),
        ["locate", staged, actual] => {
            let (start, actual) = (read(staged)?, read(actual)?);
            if start.len() != flash::SIZE || actual.len() != flash::SIZE {
                return Err("not 1 MiB".into());
            }
            let course = place::course(&start)?;
            let marker = MARKER as usize;
            let areas = [APP as usize..0x5_4000, marker..marker + flash::SECTOR];
            let found = place::locate(&start, &course, &actual, &areas);
            let next = match found {
                Place::Between(_, last) => last,
                Place::Inside(index, _) => index,
                Place::Nowhere => return Err("not on the simulated way".into()),
            };
            let phase = place::phase(&course, next);
            println!("{found:?} of {}, next: {phase}", course.ops.len());
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
