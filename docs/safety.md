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
- `0x72000..0x74000` for application state;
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

The board code writes the relay inactive before enabling its output driver. On
TLSR8258 this is the first thing the firmware does.
The shared application reconciles every local/network On request through the
protection latch. Protection trips and reset handling use a synchronous
platform operation that physically opens the relay before flash or network
state changes continue. Firmware panic/fault paths perform the same direct
relay-off write and show the fault LED.

Metering is also fail-closed. The relay remains physically Off until the first
decoded sample is inside the configured protection limits. The default health
policy latches a fault after 10 seconds without the first sample, after 10
seconds without a subsequent sample, or immediately on capture overflow/UART
interface reset. Timer1/SysTick enforces the two time deadlines in interrupt
context, so a scan, association, or rejoin await cannot postpone physical
relay-off. Its inhibit is sticky until the application has consumed the fault
or completed the durable reset transaction. Clearing the latch starts a new
first-sample interlock; it does not energize the relay by itself.

The control interrupt enables itself. Until 2026-12-23 it depended on the radio
driver to enable interrupts, which happens only after joining, so a plug
searching for its first network had no working button and no interrupt-driven
meter deadline.

On TLSR8258 a hardware watchdog (4 s) covers both ways the software can stop:

- the control interrupt stops: nothing feeds the watchdog, the chip resets,
  and the relay loses its drive;
- the main loop stops: the interrupt's meter deadline opens the relay after at
  most 10 s, and after 180 s without a completed metering and protection pass
  the interrupt stops feeding, so the plug restarts.

A terminal fault (panic, storage or stack failure) stops the watchdog on
purpose and keeps the relay off until the next power cycle. A restart would
restore the previous relay state, and a persistent fault would switch the load
on and off forever.

These are source, host-test, and build properties. They do not replace HIL:

- inspect the actual output during power-up, reset, brownout, watchdog/panic,
  flash failure, radio failure, and repeated reboot;
- first test without a connected mains load;
- verify local control during scan, association, retry, rejoin, and joined
  operation;
- unplug or stall the meter interface and prove the relay opens before the
  configured health deadline and stays latched Off;
- measure relay timing and current/voltage protection against calibrated
  equipment before attaching a real load.

## Minimum behaviour

Requirements from the static study of the stock firmware (2026-12-23), and what
these images do. "Present" means implemented and built, with host tests where
the behaviour is not hardware access. Nothing here is proven on hardware.

| Requirement | State | Detail |
|---|---|---|
| Relay off first at boot | present | first action, before clocks and radio |
| Restore only after a plausible meter reading | present | off until the first sample inside the limits |
| Restore only after a valid pin configuration | not applicable | pins are fixed per product; needed before any wireless installation |
| Over-current at 16 A or less, latched, no retry | present | asserted at compile time for every product; 5 s delay; needs a button press |
| Relay off when the meter is silent | present | 10 s; at once on a UART reset or capture overflow |
| Relay off on a fatal error | present | stays off until the next power cycle |
| Watchdog fed only after metering and protection | present | see above |
| Voltage limits | different | fixed at 180 V and 250 V; stock uses 85 V and 260 or 265 V |
| Limits adjustable within safe bounds | missing | no attribute or stored setting |
| Button works without a network | different | yes on a commissioned plug; on a factory-new plug a short press starts pairing instead of switching |
| Protection during network operations | gap | samples are only evaluated between network steps; during a long scan or rejoin the only protection is that the relay opens after 10 s |
| No over-temperature claim | present | no sensor is known on these boards |

The EN 50160 supply range reaches 253 V, so the 250 V limit can trip on a
healthy network and then needs a button press. This needs a decision before
real use.

GitHub Actions may upload short-lived experimental ELF/BIN/HEX and size
artifacts. No release or OTA image is hardware-qualified or published as a
supported firmware image, and the repository provides no flashing command.
