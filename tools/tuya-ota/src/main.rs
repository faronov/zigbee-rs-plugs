//! Command line of the packer; see `README.md`.

use std::path::Path;
use std::process::ExitCode;

use tuya_ota::chip::Stop;
use tuya_ota::flash::{self, Flash};
use tuya_ota::place::{self, Place};
use tuya_ota::{APP, MARKER, file, stock};

/// The flash's write lock as stock sets it.
const LOCKED: u8 = 0x1C;

const USAGE: &str = "usage:
  tuya-ota pack <loader.bin> <stock.bin> <version> <running version> <out.ota>
      An OTA file for the stock client: the loader, and the stock image that
      the loader brings back. Versions as 0x4F.
  tuya-ota check <file.ota>
      Everything the stock client checks.
  tuya-ota simulate <dump.bin> <file.ota> <staged.bin> <out.bin>
      The flash after stock has staged the file and ordered its installation,
      and the flash after stock is running again.
  tuya-ota continue <flash.bin> <out.bin>
      The flash after the plug got its power back in this state.
  tuya-ota locate <staged.bin> <actual.bin>
      Which operation a plug had reached when it lost its power on that way.
      Only the application and the marker count.
Nothing here sends or flashes anything.";

fn number(text: &str) -> Result<u32, String> {
    let digits = text.strip_prefix("0x").ok_or("version: write it as 0x4F")?;
    u32::from_str_radix(digits, 16).map_err(|error| format!("{text}: {error}"))
}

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
        ["pack", loader, stock, version, running, out] => {
            let file = file::pack(
                &read(loader)?,
                &read(stock)?,
                number(version)?,
                number(running)?,
            )?;
            file::parse(&file)?;
            write(out, &file)
        }
        ["check", path] => {
            let bytes = read(path)?;
            let parsed = file::parse(&bytes)?;
            println!(
                "version {:#x}, payload {} B, first image {} B",
                parsed.version,
                parsed.payload.len(),
                parsed.first_image
            );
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
