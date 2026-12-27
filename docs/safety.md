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

- `0x64000..0x6C000` for the plug state, including a latched fault;
- `0x6C000..0x6E000` for the APS-table journal (not used yet);
- `0x6E000..0x70000` for the Green Power Proxy Table;
- `0x70000..0x72000` for the child-table journal;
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
| The network needs a flash erase, and no reading is in order for 30 s | opens, fault |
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

"Stays open" after a restart means that the plug does not close the relay by
itself. The button or a command closes it as usual; after a fault the button has to
clear it first.

Every "closes" needs three readings in a row inside the limits, the last not
older than three seconds. A lost answer starts the row again. After a restart
the plug waits for them for up to 10 minutes, so a grid that returns weak does
not leave a freezer off for good; a command waits 10 s.

### What else protects the load

These images trip 5 s after the current or the power exceeds its limit. No
overload cut-off was found in the hardware of these plugs. A 16 A breaker
of type B or C (IEC 60898-1) trips much later, or not at all:

| Current | 16 A breaker |
|---|---|
| up to 18 A (1.13 times) | may never trip |
| 23 A (1.45 times) | within one hour |
| 41 A (2.55 times) | within 1 to 60 s |
| short circuit | within 0.1 s; this firmware is far too slow for it |

So **between 16 and 23 A the software is the main protection.**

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
| Fast current above twice the RMS current plus 2 A | suspect | fifth in a row, within 4 s; or the fifth at any distance, if the RMS current never showed that load |
| Same value in every register as in the frames before | suspect from the third | eighth in a row |

A suspect frame may be true: an inrush looks like that. Its values still count
against the limits, but it never helps to close the relay, and the 10 s and the
hour of healthy running start again after it.

After an odd fast current the plug asks again 400 ms later. That is the length of
one RMS window, so a working current channel shows the load then, and the
suspicion ends. A frame without load proves nothing and ends nothing: a
thermostat would otherwise hide a dead current channel for ever. In the
simulation a load of 3.2 s in every 3.7 s opens the relay within 6 s, 4 s in
every minute within one minute, and 0.4 s in every 2 s, almost in step with the
requests, within 2.5 minutes. If the current looks odd several times in a row,
the next requests come at shifted times.

**The energy counter is not used for protection.** One power sample a second says
nothing about a load that switches in between: a healthy 2 kW heater that runs
0.4 s in every 2 s can read 0 W in every frame while the counter runs.

`plug-controller/tests/metering.rs` runs burst-controlled heaters, thermostats,
starting motors, dimmers and half-wave loads, at many phases, on a model of the
chip that integrates their waveforms. None of them opens the relay. The model
follows the datasheet; no real BL0942 was measured.

**Not detected:** a chip whose RMS current, fast current and power all read zero
while its counter runs. Also a dead current channel with a load below about 2 A,
because the fast current then stays under its offset, and a load so short and so
well in step with the requests that no frame sees it. A channel that reads too
low, but not near zero, is found only at a steady load.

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

The format before #6 is not read; nobody has it.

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
  do not wait.
- **Energy is stored every 10 Wh**, at most every 10 s, and once more when the relay
  has opened: with the reading that came after that, so the last second counts too.
  A power cut costs at most about 10 Wh.
- **What the flash holds decides.** Every write is read back. If that fails, the
  next attempt reads first: a word of a record is never programmed twice, and a record that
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

## Flash and the control interrupt

While the flash is programmed or erased, nothing else runs, also not the
interrupt. The slowest known parts need 9 ms for a page when hot, or 6 ms plus 1 ms for
the look at the supply, and up to 0.8 s for a sector (45 to 120 ms typical). So the main loop asks
the control service first (`ControlService::allows`), for the plug state and for
the journals of the network stack alike.

- **A page waits while the meter answers**, at most 0.2 s. The UART holds
  eight bytes, 16.7 ms; an interrupt that comes 9 ms late would find some lost.
  Only withdrawals do not wait. Those of the interrupt start right after it has
  emptied the UART. One that the main loop causes may cost that reading; the relay
  is open then.
- **A sector is erased ahead of time, with the relay open.** Each journal changes
  between two sectors, and the plug state goes round eight. The one that is needed next is erased long
  before, first at every start and then after every change of sectors. At a
  start, a permit that is not valid any more is withdrawn first, in place.
- **With the relay closed, only when it is needed:** once the sector in use is three
  quarters full, for the journals half full, and then within 0.1 s after a reading in which nothing was wrong
  and the current was at most half of the limit. After 15 s of looking for such a
  moment any current inside the limits is good enough. The network goes on
  meanwhile. Each journal has its own 15 s. The next request is due 0.8 s later or more, so the plug misses no
  reading. The button waits up to 0.8 s.
- **A reading counts only if it shows the closed relay.** The chip reports its last
  complete 400 ms window, so nothing that arrives in the first second after the relay
  closed is used.
- **Never while a limit is exceeded, a reading is odd or a trip is not stored
  yet.**
- **If a store needs the erase at once,** because the second half was used up within
  seconds, for example by many children that change together, it waits for the next good
  reading, at any current inside the limits. With the slowest erase it is done after
  at most 1.9 s, or 2.9 s if the relay has just closed; the network waits so long.
  After 30 s without a good reading the relay opens with a storage fault, and then the
  sector is erased.
- **Nothing is reported as stored before it is.** A store waits, or fails. A Green
  Power frame is passed on only after its counter is stored, and a factory reset
  looks for a network only after the pairings are gone.

Under a constant load inside the limits, neither happens with the ordinary traffic of
a busy router: the relay never opens for this, and no store waits for an erase.
Simulated for four weeks at 4 to 15.9 A, and after a start from every fill level.

### Flash wear

**Nothing is written because time passes.** The plug state is written for 10 Wh that
were really used, when the relay opens or closes, on a trip, and when a setting
changes; also after a watchdog reset, and once more when that is an hour ago.
Nothing used, nothing written. The network's journals follow its traffic.

The parts are rated for 100,000 erases of each sector.

| What | A sector lasts | Sectors | Worn out after |
|---|---|---|---|
| Plug state, 3,680 W without a break | 1.3 kWh: 21 min | 8 | 32 years |
| Plug state, 1,840 W without a break | 43 min | 8 | 65 years |
| Plug state, 100 W without a break | half a day | 8 | over 1,000 years |
| Frame counters, busy router | 16,000 own frames: 4 h (estimated) | 2 | 90 years |
| Frame counters, quiet router | 2 days (estimated) | 2 | over 1,000 years |
| Child table | 8 changes | 2 | 1.6 million changes |
| Green Power, one press every minute | 1.6 h | 2 | 36 years |
| Green Power, sensor every minute | 4 days | 2 | over 1,000 years |
| Green Power, new pairings | 2 changes | 2 | 400,000 changes |
| Every start | erases one sector of each | | 100,000 starts |

### Locked flash

The stock firmware locks its whole flash chip. This firmware opens it once, at the
first start after the stock firmware:

- before anything else runs, with the relay open and only with a good supply;
- only for chips whose lock bits are known, with one write, which is read back;
- never when the journals are writable already. So the chip's status register is
  written once, not with every record. The bits for the write protect pin and the
  one-time bits keep their value.

From then on the chip does not protect the bootloader and the factory data on every
part. So the flash driver itself refuses every erase and every page outside
`0x64000..0x76000`, whoever asks.

**If the chip cannot be used, the plug stops with the relay open** until it is
plugged in again. The LED tells why:

| LED | Meaning |
|---|---|
| Two short flashes, pause | unknown flash chip; nothing was written |
| Three short flashes, pause | the chip did not unlock |
| On all the time | supply too low, or another error at the start |

There is no reset in this state, because every start may write the lock bits once.

If the plug state finds neither room nor a moment for an erase, the energy is only
counted in RAM until it does; a power cut then loses it. A new "off" setting is still
obeyed at the next start, but shows its old value. Everything that keeps the relay
open is still stored, because that needs no new record.

One harvest of random numbers, 50 ms at every start and after every 256 keys
or nonces, uses the ADC. A trip that has to be stored in the same moment on a flash
that needs the look at the supply waits for it.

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
retained mark to "not clean" and lets the watchdog restart the chip. Because of
the mark the relay stays open, whatever is stored, and the restart stores that
before anything else. If the flash refuses, the relay stays open and the
interrupt keeps trying; the main loop then runs into the same error, and the
plug restarts until the flash works. If the main loop ends with an error,
nothing closes the relay any more, not even the button. The plug waits until the
permit is withdrawn, then 30 s with the receiver off, and restarts
([order](architecture.md#end-after-an-error)). So a power cut in that time does
not close the relay either, whatever the setting. That includes a record that
was written but could not be verified. A panic cannot wait: it restarts after 4
s, and the last verified record stays until the restart. The third restart
without an hour of healthy running latches a fault. Nothing is written in the
error handler itself.

One case is left: the flash refuses to store an Off, and the power fails before a
later attempt succeeds. If the flash then works again, the old record closes the
relay.

An error before the control interrupt runs halts the plug with the relay open.

## Identity

The plug uses only the factory EUI-64, read twice with the same result. If
that fails it stops with the relay off and leaves the network state alone.
Falling back to another address would make the plug discard its network.

## What ran on hardware

On 2026-12-25 a test build of `tz3000-w0qqde0g` ran on **one bare TLSR8258 module
at 3.3 V**: no plug, no meter, no relay, no load. The build added measuring points
and a filter for the test network. The published images themselves did not run.
It had zigbee-rs core `f23c5dd`. With the core pinned now the plug has not run.

On 2026-12-27 the core's own router example, not the plug, ran on the same module.
After an error its receiver was silent for the pause of 30 s, three times in a row,
and the retained mark survived the software reset.

| Ran on the module | Result |
|---|---|
| Locked flash chip | opened once, a second start wrote nothing; the driver refused every address outside `0x64000..0x76000` |
| Erase and page write, at room temperature | 61 to 65 ms and 2.7 ms |
| Stored state over about 300 resets by the reset pin | always valid, no counter went back; only one reset cut an erase and two cut a record |
| Main loop and interrupt stopped | the watchdog restarted the chip, relay output off |
| Join, commands, restart, factory reset by the button input, joining again | work |
| On without a meter | back to off after 10 s; the relay output never switched on |
| Green Power proxy | forwards, and never before the counter is stored |
| 6.5 hours in a network | no restart, no error |
| Control interrupt | runs for up to 0.7 ms; longest gap 76 ms, during an erase |
| Stacks | 10,720 of 20,480 B and 516 of 1,024 B used |

**Not shown by this run:**

- **the meter:** the BL0942 link, its plausibility checks and its calibration;
- **the protection:** no limit was ever exceeded, nothing ever tripped;
- **a closed relay:** and so also an erase or a hang while a load is on;
- **mains:** and any real plug board, relay, LED or button;
- **a real power cut**, a sagging or low supply. The reset pin leaves the flash its
  supply, so it finishes an erase;
- short pulses on the relay output: it was read every 20 ms only. During a reset
  the pin is not driven, for up to 25 ms in these readings;
- cold and heat, another maker's flash chip, lost acknowledgements, and a child
  device behind the plug.

## Before mains

**Do not use these images on mains power yet.** The reviews found no open defect
that forbids an isolated 3.3 V bench. Of the list below, the run above covers only
the lock (3) and the erase times at room temperature (3), the watchdog restart
without a load (2) and the interrupt's times without a meter (4). Host tests and
build gates do not replace the rest.

On the bench, with an isolated current-limited 3.3 V supply, no mains and no
load. Simulate the meter:

1. **Relay polarity and start-up.** Watch PC2 from power-up through boot, reset,
   brownout, panic and repeated restarts. It must never reach the "on" level by
   itself, also not before the first instruction.
2. **Watchdog reset and marks.** The watchdog flag (`0x72` bit 0) is set after a
   watchdog reset only. The scratch registers survive that reset and are zero
   after a power cycle, also after a short one.
3. **Flash lock.** Stock locks the whole chip at its start (`0x1C`), and opens
   only `0xC0000` and above for its own writes (`0x18`). Read the chip's id and its
   status register before the first start, after it, and after a second one. The
   first must open `0x64000..0x76000`, the second must change nothing. Which chips
   the plugs have is unknown.
   **Flash times.** Measure a page and a sector erase, warm and cold. Then **flash
   interruption.** Cut the power during a trip, a record, the 4 s before a
   restart and a sector erase, many times, and compare each next start with the
   table. Do it again at the lowest supply voltage the chip runs at.
4. **Interrupt latency and radio.** Measure the interrupt's run time with and
   without a flash write, the longest gap between two interrupts, and how many
   acknowledgements are lost.
5. **Local control** during scan, association, retry, rejoin and joined operation.
6. **Meter faults.** Silence, a stalled UART and broken frames open the relay in
   the stated time.

Then with a real BL0942, by a competent person and with calibrated instruments:

7. **Frames of a real chip.** Log an hour at zero load and at a steady load. No
   frame may be implausible or suspect. Confirm the 400 ms RMS window, the one
   cycle of the fast current, and that the voltage register always moves.
   A **partly failed RMS channel under a switched load is not detected**: with
   20 A for 2.4 s in every 3.2 s (17.32 A RMS) and an RMS value that stays low,
   the simulated guard never trips. Decide on a rule from these logs.
8. **Calibration** of voltage, current, power and energy against a reference
   meter. The present factors are those of the reference board.
9. **Real switched loads:** motor, compressor, burst-controlled heater, dimmer,
   thermostat. None may trip as a meter fault.
10. **Trips** at 16 A, at the power limit and at both voltage limits: level, delay,
    and that the contacts really open under load.

## Minimum behaviour

Requirements from the static study of the stock firmware (2026-12-23), and what
these images do. "Present" means implemented and built, with host tests where
the behaviour is not hardware access. On hardware only the parts named in
[What ran on hardware](#what-ran-on-hardware) were seen, all without a load.

| Requirement | State | Detail |
|---|---|---|
| Relay off first at boot | present | first action, before clocks and radio |
| Restore only after a plausible meter reading | present | three in a row; never after a fault, see the table |
| Restore only after a valid pin configuration | not applicable | pins are fixed per product; needed before any wireless installation |
| Over-current at 16 A or less, latched, no retry | present | asserted at compile time for every product; survives a power cycle |
| Relay off when the meter is silent or contradicts itself | present | 10 s, or three to eight readings, see above |
| Relay off on a fatal error | present | first of all, before the pause of 30 s; restarts with the relay open |
| Watchdog fed only after metering and protection | present | see above |
| Voltage limits | different | fixed at 180 V and 260 V; stock uses 85 V and 260 or 265 V |
| Limits adjustable within safe bounds | left out | they are fixed on purpose |
| Button works without a network | present | paired or not; holding it for 4 s starts pairing |
| Protection during network operations | present | runs in the interrupt |
| No over-temperature claim | present | no sensor is known on these boards |

GitHub Actions may upload short-lived experimental ELF/BIN/HEX and size
artifacts. No release or OTA image is hardware-qualified or published as a
supported firmware image, and the repository provides no flashing command.
