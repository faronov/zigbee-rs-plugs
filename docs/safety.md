# Safety and destructive-operation boundaries

Smart plugs contain non-isolated mains-voltage circuitry.

- Disconnect a plug before opening it.
- Do not power an exposed plug PCB from mains while attaching a programmer.
- Use an isolated low-voltage programming setup and verify test points before
  connecting it.
- Treat custom overload protection as an additional safeguard, never as a
  certified protective device.

The EFR32 BRD4181A target is different: PC3/EXP10 is only a low-voltage logic
proof output. Do not connect it directly to a mains relay or use the proof
image as a mains-control design.

## Before any flash operation

1. Identify the exact PCB, MCU, meter, relay pin and active level.
2. Read and preserve a complete flash dump.
3. Read the fitted flash JEDEC ID and match it to the product feature.
4. Preserve factory identity, calibration, bootloader, rollback, and network
   state required by the intended recovery plan.
5. Verify the image/linker geometry. A Tuya manufacturer/model string is not
   sufficient evidence.

The two `_TZ3000_gjnozsaz` targets have different flash capacities. Selecting
the wrong one can read or erase the wrong factory sector.

## Protected persistence

TLSR8258 products reserve:

- `0x6C000..0x70000` for the APS-table and Green Power journals (not used yet);
- `0x70000..0x72000` for the child-table journal;
- `0x72000..0x74000` for application state, including a latched fault;
- `0x74000..0x76000` for credentials and frame-counter bounds.

On 1 MiB parts, `0xD8000..0x100000` holds the stock pin configuration, factory
credentials, calibration and EUI-64. No code may write it, and a dump of it
must never be published.

The EFR32 proof reserves:

- `0x00000000..0x00004000` for the bootloader;
- `0x00078000..0x0007C000` for application state;
- `0x0007C000..0x00080000` for security state.

Never raw-erase a security journal as a factory reset. The reset path writes a
credential-free record while preserving the global and Trust Center outgoing
counter upper bounds, preventing a later key/counter pair from being reused.

The required local-reset order is:

1. logical relay Off plus synchronous physical relay Off acknowledgement;
2. durable application checkpoint recording relay Off;
3. security reset preserving counter bounds;
4. durable child-table clear on parent-capable TLSR8258 products;
5. recommission scheduling;
6. fresh steering on a later application step.

If the application checkpoint fails, network reset and steering must not
start. Do not replace this sequence with sector erases or a full-chip erase.

For stock-to-Rust migration, remove the old coordinator device/link-key entry
before the first Rust commissioning when the coordinator still remembers the
same factory EUI-64 and a higher replay floor. After Rust commissioning, keep
the security journal intact across ordinary factory reset.

## Fail-safe relay behavior

Opening the relay is the first thing the firmware does, before any clock is
set up. From then on one object decides about the relay:
`zigbee_plug_core::SafetyGuard`. It runs in a 10 ms interrupt together with the
meter link, the button, the LED and the watchdog. Zigbee scans and joins block
the main loop for tens of seconds; they do not delay any of this.

**The relay closes** only when three readings in a row, none older than three
seconds, are inside the limits. This holds for a network command, for the
button, and for the state restored after a restart. An On is refused while a
limit is exceeded. An On that waits longer than 10 s for the meter is dropped;
a restore waits up to 10 minutes, so a grid that returns weak does not leave a
freezer off for good.

**The relay opens and stays open** on:

| Fault | When |
|---|---|
| over-current, over-power, over-voltage, under-voltage | 5 s after the first reading outside the limits; two good readings in a row end the count |
| meter silent | 10 s without a plausible reading |
| meter implausible | three contradictory readings in a row |

A reading is implausible if its power exceeds voltage times current, if the
chip reports power and "no load" together, if the mains frequency is outside
45 to 65 Hz, if the energy counter stands still under load, or if eight frames
are identical in every register. A steady load and no load at all stay valid
for any length of time: the voltage register resolves 63 uV and always moves
on a live supply. That last assumption needs confirmation on hardware.

**A latched fault survives everything** except a short press: power cycles,
watchdog resets, a factory reset, and leaving the network. The press only
clears it; switching on takes another press or command.

With the relay open, nothing latches. An over-voltage at night does not leave a
plug dead that was off anyway.

## What a restart does

The relay returns to its previous state, except that it stays off and shows a
fault when:

- a fault was latched;
- a limit other than under-voltage was exceeded when power was lost, or within
  the minute before. Under-voltage is left out because every power cut looks
  like one while the supply runs down;
- the watchdog reset the plug for the third time without an hour of normal
  running in between. A power cycle neither counts nor resets that count;
- the stored state exists but cannot be read.

Relay state and safety state share one checksummed record. A change is written
at the start of the next main-loop pass, before the network step that may
block. Every start is written before the network is touched.

A watchdog reset can come before the main loop had a chance to write. The
interrupt therefore keeps the guard state in two scratch registers that only a
power cycle clears, and the next start reads them.

One gap remains: if a limit is first exceeded while a network step blocks the
main loop, **and** the power fails before that step ends, nothing has been
stored. The plug then restores the relay after three good readings, and trips
again after 5 s if the overload is still there.

## Watchdog

Only the interrupt feeds the hardware watchdog (4 s), and only after it
enforced the protection:

- the interrupt stops: nothing feeds the watchdog, the chip resets, and the
  relay loses its drive;
- the main loop stops: protection, button and LED keep working, but the plug no
  longer obeys the network. After 120 s with the relay closed, or 180 s with it
  open, the interrupt stops feeding. A single join attempt can take more than a
  minute.

A meter that never answers does not cause resets. The relay stays open, the
fault LED is on, and the plug keeps routing.

A terminal error (panic, storage or stack failure) stops the watchdog on
purpose and keeps the relay off until the next power cycle. Its cause would
still be there after a restart.

## Identity

The plug uses only the factory EUI-64, read twice with the same result. If
that fails it stops with the relay off and leaves the network state alone.
Falling back to another address would make the plug discard its network.

## Not proven

These are source, host-test, and build properties. They do not replace tests on
hardware:

- inspect the actual output during power-up, reset, brownout, watchdog/panic,
  flash failure, radio failure, and repeated reboot;
- confirm that the scratch registers survive a watchdog reset and are zero
  after a power cycle;
- first test without a connected mains load;
- verify local control during scan, association, retry, rejoin, and joined
  operation;
- unplug or stall the meter interface and prove that the relay opens;
- log an hour of frames at zero load and at a steady load, and confirm that no
  frame is judged implausible;
- measure relay timing and current/voltage protection against calibrated
  equipment before attaching a real load.

## Minimum behaviour

Requirements from the static study of the stock firmware (2026-12-23), and what
these images do. "Present" means implemented and built, with host tests where
the behaviour is not hardware access. Nothing here is proven on hardware.

| Requirement | State | Detail |
|---|---|---|
| Relay off first at boot | present | first action, before clocks and radio |
| Restore only after a plausible meter reading | present | three in a row; never after a fault, see above |
| Restore only after a valid pin configuration | not applicable | pins are fixed per product; needed before any wireless installation |
| Over-current at 16 A or less, latched, no retry | present | asserted at compile time for every product; survives a power cycle |
| Relay off when the meter is silent or contradicts itself | present | 10 s, or three readings |
| Relay off on a fatal error | present | stays off until the next power cycle |
| Watchdog fed only after metering and protection | present | see above |
| Voltage limits | different | fixed at 180 V and 260 V; stock uses 85 V and 260 or 265 V |
| Limits adjustable within safe bounds | missing | no attribute or stored setting |
| Button works without a network | present | paired or not; holding it for 4 s starts pairing |
| Protection during network operations | present | runs in the interrupt |
| No over-temperature claim | present | no sensor is known on these boards |

GitHub Actions may upload short-lived experimental ELF/BIN/HEX and size
artifacts. No release or OTA image is hardware-qualified or published as a
supported firmware image, and the repository provides no flashing command.
