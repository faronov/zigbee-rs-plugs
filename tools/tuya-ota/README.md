# Wireless installation on a stock Tuya plug

> **Experimental. Tested on a bare module, never on a plug.** This directory
> only builds files and simulates them. It sends and flashes nothing.

A stock TS011F plug (Tuya ZTU module, TLSR8258, 1 MiB flash) can take an image
through its own OTA client. Its bootloader copies the image over the running one:
no second slot, no trial start, no way back. So the first image has to bring the
way back along.

## The first image

[`firmware/tuya-return`](../../firmware/tuya-return) answers one question: does
an image of ours start behind the stock bootloader, and does stock come back
without opening the plug? It has no radio, relay, button or meter code.

1. The stock client downloads one file: the loader, and a copy of the stock
   image behind it.
2. The bootloader installs the loader.
3. The loader checks the flash, the bootloader and the stock copy. Before these
   checks pass it writes nothing and touches no pin.
4. It blinks the LED for 20 s and copies stock back, with the same supply check
   (at least 2.8 V) and the same flash lock as stock.
5. It compares the copy, clears the bootloader's order and restarts into stock.

A failure anywhere ends in a watchdog restart and another attempt.

**Only for one target:** `_TZ3000_w0qqde0g` with stock 1.0.14 and exactly the
known bootloader. With another bootloader or flash size the loader does nothing at
all, which leaves that plug **without working firmware**. Never offer the file to
another device.

## What a power cut does

| Moment | Result |
|---|---|
| Download | harmless |
| Stock writes the order to install | short window, **plug lost** |
| Bootloader erases | starts over |
| Bootloader copies the loader, well under 0.1 s | **plug lost** |
| Loader waits, sets its order, copies, finishes | stock comes back by itself |
| A **second** cut, while the bootloader finishes the loader's work | **plug lost**: up to 1,211 pages, a few seconds |

"Lost" has two forms. If nothing was copied yet, the plug just does not start. If
the copying had begun, the next start copies without end over the **whole** flash,
including the bootloader, the calibration, the address and the credentials. So do
not plug a plug that does not come back in again: every start destroys more.

A lost plug needs SWire, that is, opening it, and a **full backup of that very
plug** for the data that exists nowhere else. The windows of the bootloader belong
to every stock update too, and there they are longer: a stock image has about 50
times the pages of the loader.

## Rehearsal on a module

2026-12-24, on a bare ZTU module with the stock bootloader, stock 1.0.14 and the
pin configuration of the plug, at 3.3 V.

| Test | Result |
|---|---|
| 4 complete runs over the air, through the stock OTA client | the loader ran within 2 s after the download, stock 37 s later, in the same network without pairing |
| Flash after each run | equal to the simulation, byte for byte; stock only added to its own records |
| 63 stops with the reset pin while the loader worked | stock came back every time |
| 3 stops in the bootloader's own windows | plug lost, as simulated; restored over SWire from the backup each time |
| The endless copy after 6 s | 12,929 pages, equal to the model in every byte |

The last run and the last 12 stops used exactly the image that this source gives.
The others used a build with a rehearsal option for another board, removed since:
the same size, 305 of 5,840 bytes different.

Difference found, now in the simulation: an interrupted erase can leave **zeros**
in the sector, not only bits that are already erased.

**Not proven:** real power cuts and a cold start without power (the resets kept
the flash supplied, and only 2 of 21 interrupted an erase half-way), a supply
that sags, a plug with its own power supply, relay, meter and button.

## Use

```sh
firmware/tuya-return/build.sh      # target/tuya-return.bin
cargo run --release -p tuya-ota -- \
    pack tuya-return.bin stock-1.0.14.bin 0x4F 0x4E out.ota
cargo run --release -p tuya-ota -- check out.ota
```

After its return stock reports its old version again and would take the same file
again. Stop offering the file as soon as the download is complete.

## Simulation

`cargo test -p tuya-ota` tests the file format, the flash and a model of the
bootloader. The tests with real code print `SKIPPED` unless these are set:

| Variable | Content |
|---|---|
| `TUYA_DUMP` | 1 MiB dump of a plug with stock 1.0.14 |
| `TUYA_LOADER` | `tuya-return.bin` |
| `ALL_CUTS` | every operation instead of a selection, about half an hour |

They run the stock client's own checks, the real bootloader and the real loader
on a small TC32 interpreter, with and without power cuts. **No stock code is in
this repository.** A dump holds the plug's credentials: keep it private.

To compare a real module with the simulation:

| Command | Gives |
|---|---|
| `simulate <dump> <file> <staged> <out>` | the flash before the installation and at the end |
| `locate <staged> <flash>` | the operation at which a module was stopped |
| `continue <flash> <out>` | the flash after the next start from that state |

The interpreter knows the flash, the watchdog, the ADC and GPIO registers only.
It has no radio, no timing and no analog behaviour.
