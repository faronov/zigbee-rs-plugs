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
3. The loader checks the size of the flash, the bootloader and the stock copy. If
   the pin configuration is the known one, it blinks the LED for 20 s.
4. It copies stock back and compares every byte, up to five times.
5. It clears the bootloader's order and restarts into stock.

**It writes nothing that it is not sure of.** Before every single write it wants a
steady supply of at least 2.8 V, measured then, and waits for it as long as it takes.
If the flash is not 1 MiB, or the bootloader or the stock copy is not the known one,
it writes nothing at all and stays in the RAM. Such a plug does not come back by itself
and has to be opened, but the loader has changed nothing in it. What another stock
client or bootloader, or a smaller flash, did before the loader ran is not tested. The
loader waits without a restart: the bootloader's own copying looks neither at the supply
nor at the result.

**Only for one target:** `_TZ3000_w0qqde0g` with stock 1.0.14. The loader cannot
refuse another device, because then it is too late. Whoever offers the file has to
make sure of it. `pack` and `check` accept only the rehearsed loader and exactly
stock 1.0.14. The maker of the flash is not checked, and only GigaDevice was tried on
hardware.

**What cannot be read over the air:** the bootloader, the maker of the flash and
the pin configuration. A plug with another bootloader is a risk that remains.

## What a power cut does

| Moment | Result |
|---|---|
| Download | harmless |
| Stock writes the order to install | short window, **plug lost** |
| Bootloader erases | starts over |
| Bootloader copies the loader, well under 0.1 s | **plug lost** |
| Loader waits, sets its order, copies, finishes | stock comes back by itself |
| A **second** cut, while the bootloader finishes the loader's work | **plug lost**: up to 1,211 pages, a few seconds |
| A flash page that never takes the data | not repaired: the bootloader then copies without comparing |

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

| Test | This loader | Two earlier versions |
|---|---|---|
| Complete runs over the air, through the stock OTA client | 2 | 5 |
| Stops with the reset pin while the loader worked: stock came back every time | 26 | 88 |
| Real power cuts: during the download, blinking, erasing twice, copying twice, and a cold start after a run | 7 | - |
| Stops in the bootloader's own windows: plug lost, as simulated, restored over SWire from the backup | - | 3 |

In each complete run the loader started within 2 s after the download, and stock was
back about 35 s later, in the same network without pairing. The flash was equal to
the simulation, byte for byte; stock only added to its own records. After every stop
and every power cut of this loader (the last stop came just after it had finished) the
bootloader, the pin configuration, the credentials, the calibration and the address were
unchanged, and stock had locked the flash again.

The earlier versions were replaced after a review, not because a rehearsal failed: they
would have refused one maker's flash (Zbit), one half-written form of their order would
have passed for a valid one, or they would have written on a bad supply in the end.

**An interrupted erase leaves random bits.** 3 of the 26 stops hit an erase half-way,
one of them the erase of the order. If each bit is random by itself, at most about 2 in
10,000 of such cuts leave something that the bootloader takes for an order, and then the
plug is lost. This cannot be avoided, and stock's own updates have it too.

**Not proven:** a power cut while the loader writes its order (0.2 s) or in the
bootloader's own windows. No stop left a half-written order. Also not: a supply that
sags, flash of another maker than GigaDevice, and a plug with its own power supply,
relay, meter and button.

## Use

```sh
firmware/tuya-return/build.sh
cargo run --release -p tuya-ota -- \
    pack firmware/tuya-return/target/tuya-return.bin stock-1.0.14.bin out.ota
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

For every write to the bootloader's marker the tests also compute all half-written
states that would pass for a valid order. An interrupted **erase** of the marker is
tested with samples only.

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
