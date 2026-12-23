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
2. durable plug state recording relay Off and the default start-up setting;
3. security reset preserving counter bounds;
4. durable child-table clear on parent-capable TLSR8258 products;
5. recommission scheduling;
6. fresh steering on a later application step.

If that store fails, network reset and steering must not start. Do not replace this sequence with sector erases or a full-chip erase.

For stock-to-Rust migration, remove the old coordinator device/link-key entry
before the first Rust commissioning when the coordinator still remembers the
same factory EUI-64 and a higher replay floor. After Rust commissioning, keep
the security journal intact across ordinary factory reset.

## Fail-safe relay behavior

Opening the relay is the first thing the firmware does, before any clock is
set up. From then on one object decides about the relay:
`zigbee_plug_core::SafetyGuard`. It runs in a 10 ms interrupt together with the
meter link, the button, the LED, the watchdog and the stored inhibit. Zigbee
scans and joins block the main loop for tens of seconds; they do not delay any
of this.

This table is the whole behaviour. `plug-controller/tests/situations.rs` has
one case for every row, with the same text, and fails if the two differ.
"Fault" means latched: only a short press clears it, and switching on then takes
another press or command. The setting is `StartUpOnOff`; without a mention it is
"previous", the default.

| Situation | Relay |
|---|---|
| On, and three good readings in a row | closes |
| On, but the meter stays silent for 10 s | stays open |
| On while a limit is exceeded | stays open |
| Current or power above its limit for 5 s | opens, fault |
| Voltage above its limit for 5 s | opens, fault |
| Voltage below its limit for 5 s | opens, fault |
| Meter silent for 10 s | opens, fault |
| Meter contradicts itself three times in a row | opens, fault |
| Meter confirmed as broken | opens, fault |
| On, but the flash cannot be written | stays open, fault |
| On after a fault, before the button was pressed | stays open, fault |
| On for a limited time ends while the main loop hangs | opens |
| Power returns: was closed for 10 s or longer | closes |
| Power returns: the supply sagged before it failed | closes |
| Power returns: failed again while the relay waited for the meter | closes |
| Power returns: failed again within 10 s after the relay closed | stays open |
| Power returns: was off | stays open |
| Power returns: switched off by button while the main loop hung | stays open |
| Power returns: an On was accepted, but the relay never closed | stays open |
| Power returns: was closed for less than 10 s | stays open |
| Power returns: was on for a limited time | stays open |
| Power returns: failed during an overload, before the trip | stays open, fault |
| Power returns: the same while the overload pulled the voltage down | stays open, fault |
| Power returns: failed right after any trip | stays open, fault |
| Power returns: the stored state is lost | stays open, fault |
| Power returns, setting off | stays open |
| Power returns, setting on: was off | closes |
| Power returns, setting on: failed within 10 s after the relay closed | stays open |
| Power returns, setting toggle: was off | closes |
| Power returns, setting toggle: was on | stays open |
| Power returns, setting on: a fault is latched | stays open, fault |
| Power returns: the setting changed to off just before the main loop hung | stays open |
| Power returns: switched off while the flash refused, then a fatal error | stays open |
| Restart after a fatal error, with any setting | stays open |
| Watchdog reset: was closed and nothing was wrong | closes |
| Watchdog reset: any limit was exceeded, also under-voltage | stays open |
| Watchdog reset: switched off by button since | stays open |
| Watchdog reset: a long press asked for a factory reset | stays open |
| Watchdog reset: was on for a limited time | stays open |
| Watchdog reset: the retained mark is missing or damaged | stays open |
| Reset that the watchdog flag does not confirm | stays open |
| Watchdog reset, setting on: was off | stays open |
| Watchdog reset, setting on: was closed and nothing was wrong | closes |
| Watchdog reset, setting toggle | stays open |
| Watchdog reset: the setting changed to off just before the main loop hung | stays open |
| Watchdog reset, setting off | stays open |
| Third watchdog reset without an hour of healthy running between | stays open, fault |

Every "closes" needs three readings in a row inside the limits, the last not
older than three seconds. A lost answer starts the row again. After a restart
the plug waits for them for up to 10 minutes, so a grid that returns weak does
not leave a freezer off for good; a command waits 10 s.

**Closing uses up the permission to close again.** The stored state stops
allowing a restart before the contact closes, and allows one again after 10 s of
healthy running. So a load whose start makes the supply collapse is connected
once, not in an endless loop. Waiting with the relay open uses up nothing. The
price: if the power fails twice in a row, with the second failure less than 10 s
after the load came back, the plug stays off until someone switches it on. With
"on" or "toggle" that lasts for one restart, because the next record says "off"
and these settings then close the relay again.

A violation lasts from its first bad reading until two good ones in a row, and
one clock counts for all limits. With the relay open nothing latches: an
over-voltage at night does not leave a plug dead that was off anyway.

### When a reading counts as false

A frame with a good checksum can still be wrong.

| Finding | One frame | Relay opens |
|---|---|---|
| Power above voltage times current, or together with the chip's "no load" flag | rejected | third in a row |
| Mains frequency outside 45 to 65 Hz | rejected | third in a row |
| Fast current above twice the RMS current plus 2 A | suspect | fifth in a row, within 4 s |
| Same value in every register as in the frames before | suspect from the third | eighth in a row |

A suspect frame may be true: an inrush looks like that. Its values still count
against the limits, but it never helps to close the relay, and the plug is not
"healthy" while it lasts.

After a suspect fast current the next request comes earlier, by 130 ms more each
time. A heater that switches in step with the requests would otherwise look the
same in every frame.

**The energy counter is not used for protection.** One power sample a second says
nothing about a load that switches in between: a healthy 2 kW heater that runs
0.4 s in every 2 s can read 0 W in every frame while the counter runs.

`plug-controller/tests/metering.rs` runs burst-controlled heaters, thermostats,
starting motors, dimmers and half-wave loads, at many phases, on a model of the
chip that integrates their waveforms. None of them opens the relay. The model
follows the datasheet; no real BL0942 was measured.

**Not detected:** a chip whose RMS current, fast current and power all read zero
while its counter runs. Also a dead current channel with a load below about 2 A,
because the fast current then stays under its offset.

That the voltage register always moves on a live supply is an assumption. It
needs confirmation on hardware.

## The start-up setting

`StartUpOnOff` (OnOff cluster, attribute `0x4003`) is the standard attribute:
`0x00` off, `0x01` on, `0x02` toggle, `0xFF` previous. It covers every restart,
after a power cut and after a hang. A change applies
from the next start. One that forbids closing is stored before the next network
step; one that allows it within 10 s. A factory reset, and the Basic cluster's reset command,
return it to "previous". A stored value that is not one of the four means off.

No quirk or converter is needed, because the firmware reports its own names:

| Hub | With `Zigbee-RS` / `TS011F-…` | With the stock names |
|---|---|---|
| zigbee-rs-hub | select `power_on_behavior` from the readable attribute | the Tuya definition replaces it |
| Zigbee2MQTT 26.143.0 | select `power_on_behavior`: off, on, toggle, previous; writes `startUpOnOff` | `power_outage_memory`, writes Tuya's `0x8002`, which fails here |
| ZHA | select "Start-up behavior" for every OnOff server that has the attribute | the same |

Zigbee2MQTT was asked with its own code and a model of this plug. For the other
two this follows from their source. None was tried with a plug.

## What is stored, and when

Relay state, fault, watchdog resets, setting and energy are one checksummed
32-byte record (`plug-controller/src/state_log.rs`).

- **The interrupt withdraws.** A trip, the first reading above a current, power
  or voltage limit, and a relay state that is no longer true each clear bits in
  the newest record. That is one short program operation, within one interrupt
  (10 ms), whatever the main loop is doing. Any cleared bit counts, so a cut in
  the middle inhibits too. The same happens before the relay closes.
- **The main loop records.** "Closed" is stored only after the relay was closed
  for 10 s without any trouble. A change that allows a restart to close the relay
  comes at least 10 s after the last record. Faults, and changes that forbid it,
  do not wait. Energy is stored once a minute.
- **What the flash holds decides.** Every write is read back. If that fails, the
  next attempt reads first: a word is never programmed twice, and a record that
  could not be verified is withdrawn too if it turns out to be whole.
- **A lost record is a fault.** Each record marks its predecessor as replaced. If
  the newest one becomes unreadable, the plug does not go back to an older one.

**One gap remains.** Under-voltage, a silent meter and a contradictory meter have
no warning before they trip. If the power fails in the same interrupt, before
the first bit is programmed, the relay closes once more after three good
readings. A cut at any later point inhibits; the tests try every bit. The next
trip is stored like any other, so this does not repeat by itself.

If the flash cannot store an inhibit for half a second, the relay opens. If it
cannot be written at all, the relay never closes.

Every reset without a power cycle counts as a watchdog reset, also one from a
programmer. The third in an hour needs a press of the button.

After a watchdog reset the record alone is not enough. The hardware's watchdog
flag must be set, and two scratch registers that only a power cycle clears must
hold the exact mark that the interrupt keeps there while the relay is closed and
nothing is wrong. The interrupt reads that mark back after every change; a
register that does not take it is a fault.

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

A fatal error (panic, storage or stack failure) opens the relay, sets the
retained mark to "not clean" and lets the watchdog restart the chip after 4 s.
Because of the mark the relay stays open, whatever is stored, and the restart
stores that before anything else. If the flash refuses, the relay stays open and
the interrupt keeps trying; the main loop then runs into the same error, and the
plug restarts until the flash works. The third restart without an hour of healthy
running latches a fault. Nothing is written in the error handler itself.

One case is left: the flash refuses to store an Off, and the power fails before a
later attempt succeeds. If the flash then works again, the old record closes the
relay.

An error before the control interrupt runs halts the plug with the relay open.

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
  after a power cycle, and that the watchdog flag (`0x72` bit 0) tells the two
  apart;
- cut the power during a trip, a store and a sector erase, many times, and
  compare the next start with the table;
- measure how long the interrupt takes when it programs an inhibit, and whether
  a radio acknowledgement still arrives in time;
- first test without a connected mains load;
- verify local control during scan, association, retry, rejoin, and joined
  operation;
- unplug or stall the meter interface and prove that the relay opens;
- log an hour of frames at zero load and at a steady load, and confirm that no
  frame is judged implausible or suspect;
- measure relay timing and current/voltage protection against calibrated
  equipment before attaching a real load.

## Minimum behaviour

Requirements from the static study of the stock firmware (2026-12-23), and what
these images do. "Present" means implemented and built, with host tests where
the behaviour is not hardware access. Nothing here is proven on hardware.

| Requirement | State | Detail |
|---|---|---|
| Relay off first at boot | present | first action, before clocks and radio |
| Restore only after a plausible meter reading | present | three in a row; never after a fault, see the table |
| Restore only after a valid pin configuration | not applicable | pins are fixed per product; needed before any wireless installation |
| Over-current at 16 A or less, latched, no retry | present | asserted at compile time for every product; survives a power cycle |
| Relay off when the meter is silent or contradicts itself | present | 10 s, or three to eight readings, see above |
| Relay off on a fatal error | present | restarts with the relay open |
| Watchdog fed only after metering and protection | present | see above |
| Voltage limits | different | fixed at 180 V and 260 V; stock uses 85 V and 260 or 265 V |
| Limits adjustable within safe bounds | left out | they are fixed on purpose |
| Button works without a network | present | paired or not; holding it for 4 s starts pairing |
| Protection during network operations | present | runs in the interrupt |
| No over-temperature claim | present | no sensor is known on these boards |

GitHub Actions may upload short-lived experimental ELF/BIN/HEX and size
artifacts. No release or OTA image is hardware-qualified or published as a
supported firmware image, and the repository provides no flashing command.
