# Cross-platform plug architecture

The smart-plug lifecycle lives in a shared, statically composed application
model, not in platform firmware.

The dependency direction is:

```text
application/profile  endpoint, clusters, relay/protection/meter behavior
product              identity, profile/policy selection, layout, persistence
board                fitted pins and exclusive physical resources
platform/chip HAL    clocks, GPIO, timers, flash controller, AES, radio
```

The protocol path remains:

```text
ZigbeePlug profile
        |
plug-router-app
        |
router-app -> zigbee-runtime -> BDB/ZCL/ZDO/APS/NWK/MAC
        |
platform MAC/HAL
```

## Ownership boundaries

### Application and profile

- `zigbee-plug-profile` owns the reusable Smart Plug endpoint and its On/Off,
  Electrical Measurement, and Metering mapping.
- `plug-core` owns the safety guard, limits, settings and the stored record.
  `plug-controller` combines the guard with button, LED and watchdog policy in
  one `ControlService`.
- [`apps/plug-router`](../apps/plug-router/) owns the common router lifecycle
  described below. It knows only narrow capabilities (`LocalControl`,
  `MeterService`, `PlugClock`, and `NvStorage`), never GPIO registers or a
  concrete flash device.

### Product

A product contract owns the concrete identity, flash geometry and partitions,
storage journals, application policy/profile selection, calibration, and role
limits. A product may select a reusable shared profile without copying it.
For example:

- each TLSR8258 product crate names one `FlashLayout`, one board, its
  protection limits and, for BL0937, its calibration; the composition root
  opens the shared journals over that layout and instantiates the shared
  `ZigbeePlug` profile;
- `plug-efr32-proof-product` owns the proof identity, always-on End Device
  policy, synthetic development meter, application/security journals, and
  `products/plug-efr32-proof/link/memory.x`.

Shared layout catalogs and journal implementations may be reused, but the
product remains the call site that selects them. A board never chooses a model
string, security policy, or protected partition.

### Board

A board crate describes only fitted hardware and hands out single-owner typed
resources:

- exact relay, LED, button, meter, and voltage-guard pins;
- peripheral ownership tokens such as UART, ADC, AES, clocks, or internal
  flash;
- active levels and conservative initial GPIO configuration.

Board crates do not depend on `zigbee-runtime` or `plug-router-app`. The board
may expose an exclusive physical flash token, but the product decides how that
flash is partitioned and what persistence policy uses it.

### Firmware composition root

Firmware `main.rs`/platform modules:

1. initialize the chip and take the board resources;
2. install the selected MAC/crypto/clock mechanisms;
3. ask the product to construct profile, policy, and storage;
4. construct the typed router frontend and shared plug app;
5. enter the platform event loop.

The firmware roots do not reimplement commissioning, reset, reporting,
protection, metering checkpoints, or child persistence.

## `PlugRouterApp` and `AlwaysOnEndDevicePlugApp`

Both public wrappers in `plug-router-app` own the same private `PlugCore`.
Their only difference is the statically selected network frontend.

### `PlugRouterApp`

`PlugRouterApp` wraps
[`router_app::ParentRouterApp`](https://github.com/faronov/zigbee-rs/blob/f23c5dd2c9b593df7303751a8bf2d62a52ad37ce/apps/router/src/app.rs).
It requires:

- a `ParentMacDriver`;
- the typed `zigbee_runtime::role::Router`;
- a `ChildTableStore`, normally through `PersistentChildren`.

It therefore links child admission/serving and restores a durable child table
before parent service begins. The TLSR8258 products use this composition.

### `AlwaysOnEndDevicePlugApp`

`AlwaysOnEndDevicePlugApp` wraps
[`router_app::AlwaysOnEndDeviceApp`](https://github.com/faronov/zigbee-rs/blob/f23c5dd2c9b593df7303751a8bf2d62a52ad37ce/apps/router/src/app.rs).
It needs only `MacDriver`, and its role is statically
`zigbee_runtime::role::EndDevice`.

This is a receiver-on-when-idle, mains-powered leaf. It joins and rejoins
through a parent but neither routes nor admits children. The EFR32 proof uses
it. The core now also has a parent MAC for this chip family
(`Efr32s2RouterMac`), which the proof does not adopt. Its manifests leave the
`zigbee-runtime/router` feature disabled, so route, parent, and child-table
capacities are absent rather than merely unused. The product allocates no
child journal.

### Shared `PlugCore` behavior

The private core is the single implementation of:

- the restart policy: previous relay state, or a fault that keeps it off;
- the exchange between the ZCL OnOff attribute and the relay, both ways. A
  local change wins, and an On the guard refuses becomes Off;
- `ControlService::store` before and after every network step: a changed relay
  state, fault or setting, and the energy every 10 Wh. It takes the newest
  reading first;
- the erased sectors: `make_room` for the plug state and `SpareSector::prepare`
  for the journals of the network stack, in every pass;
- the mandatory 100 ms On/Off tick;
- cluster values from the newest meter sample;
- network-status-to-LED mapping;
- relay off and that stored, before a local or network-requested factory
  reset clears security state and the child journal.

It does **not** decide about protection. That is `SafetyGuard`, reached only
through `ControlService`.

The finite `step()` sequence is intentionally observable and host-tested.

### Control interrupt

`LocalControl` has one method: use the `ControlService` with the platform's
control interrupt masked. The interrupt itself runs every 10 ms:

```text
meter link -> SafetyGuard readings
          -> ControlService::tick: deadlines, button, LED
          -> drive relay and LED
          -> retained mark
          -> ControlService::secure: withdraw from flash what is not true
          -> feed the watchdog, if the main loop is alive
```

The host tests run the same `ControlService` against a simulated interrupt, so
they cover what happens while the main loop is blocked. Platform code owns pins,
timer and UART, and no policy.

On TLSR8258 the interrupt must stay short: while it runs, an acknowledgement
waits. It does not divide, and a complete meter frame costs a few multiplications
once a second. It programs flash only when a trip, an overload or a changed
relay must become durable. That takes a few milliseconds and can cost
an acknowledgement; the sender then repeats its frame. Erasing a sector is left to the main
loop.

### Flash writes of the main loop

```text
SecurityStateJournal, ChildTableJournal,
GpProxyJournal                               zigbee-runtime
  in Prepared                                plug-router-app: tells the sectors
                                             where the newest record is
  on Sectors                                 plug-controller: splits pages, erases
                                             the next sector ahead of time
  with AllowedMoments                        plug-router-app: masks the interrupt
    -> ControlService::allows                the only place with the rules
  on PartitionFlash                          the platform's flash
```

A new journal needs an implementation of `Journal`, which names its sectors, and
its store trait on `Prepared`. The condition: after a successful store the last
written sector holds everything that counts. `locate` runs once at every start,
while the relay is open. The router keeps the Green Power store as a trait object, so
that journal borrows its `Sectors`, and the firmware's main loop prepares them. For the rules see
[`safety.md`](safety.md#flash-and-the-control-interrupt).

`ControlService` owns the plug state's flash partition, so the interrupt and
the main loop cannot write it at the same time. Other partitions belong to the
main loop. The HAL runs every flash command with interrupts masked; if the
voltage guard is busy, the interrupt tries again 10 ms later.

## Platform compositions

### TLSR8258 parent plugs

`firmware/tlsr8258-plug` selects exactly one product feature. Both products
share one composition (`src/app.rs`) and the BL0942 on PB1/PB7.

It builds `ParentRouterApp + PersistentChildren + PlugRouterApp`. Timer0
is the clock of the application and of the control service. Timer1 only makes the
10 ms of the control interrupt: it starts over at zero each time (`ControlClock`,
tested on a model of both timers). The interrupt starts
before the network stores are opened. Every object that lives until reset (device, stores,
application, root future) sits in static RAM the linker accounts for, not on
the stack.

### EFR32MG21 BRD4181A relay proof

`firmware/plug-efr32-proof` builds:

```text
Efr32s2SoftMac
  + ZigbeeDevice<_, EndDevice>
  + AlwaysOnEndDeviceApp
  + AlwaysOnEndDevicePlugApp
```

It is configured `PowerMode::AlwaysOn`. The board supplies PD2, PB0,
PC3/EXP10, clocks, and the sole internal-flash token. The product supplies the
identity, shared Smart Plug profile, software-AES startup KAT policy,
synthetic meter, and application/security journals.

This is a compile/link portability proof only. It does not establish EFR32
radio, flash, GPIO, entropy, low-power, mains, or metering behavior on
hardware.

## Persistence partitions

### TLSR8258 products

Both 512 KiB and 1 MiB layouts use the same protected low-flash boundaries:

| Range | Owner | Purpose |
|---|---|---|
| `0x00000..0x64000` | Product firmware image | Image must end **strictly before** `0x64000` |
| `0x64000..0x6C000` | Product persistence | Plug state (`StateLog`), a ring of eight sectors |
| `0x6C000..0x6E000` | Product persistence | Reserved for APS bindings, groups and application link keys |
| `0x6E000..0x70000` | Product persistence | Green Power Proxy Table |
| `0x70000..0x72000` | Product persistence | Two-sector durable child-table journal |
| `0x72000..0x74000` | - | Not used |
| `0x74000..0x76000` | Product persistence | Zigbee credentials and crash-safe frame-counter bounds |

Geometry-specific protected regions are:

| Geometry | Additional defined regions |
|---|---|
| 512 KiB | factory/read-only `0x76000..0x78000`; the remaining upper flash is not exposed by the current product storage API |
| 1 MiB | stock records `0xD8000..0xFE000`, never written; factory/read-only `0xFE000..0x100000`; gaps are not writable product storage |

On 1 MiB parts the stock records are the Tuya network storage, the bootloader
marker (`0xF7000`), the pin configuration (`0xF8000`), a per-device record
(`0xF9000`) and factory credentials (`0xFB000`). Earlier revisions listed
`0x96000..0xFC000` as a candidate for an energy journal; that range overlapped
them and is gone.

The board creates one `OnboardFlash` token. The composition root consumes it
once and receives one single-use token per partition. The linker scripts export
all boundaries and reject an image at or above the first journal. The build
helper independently checks the ELF, binary size, RAM/cache/stack layout, and
linked journal/router symbols. Every erase and program first checks the stack
guard, and is one step with the interrupts masked. When a sector may be erased:
[safety.md](safety.md#flash-and-the-control-interrupt).

### EFR32MG21 proof

`products/plug-efr32-proof/link/memory.x` defines:

| Range | Purpose |
|---|---|
| `0x00000000..0x00004000` | Reserved bootloader area |
| `0x00004000..0x00078000` | Application image, 464 KiB |
| `0x00078000..0x0007C000` | Plug state (`StateLog`), two 8 KiB sectors |
| `0x0007C000..0x00080000` | Security journal, two 8 KiB sectors |
| `0x20000000..0x20010000` | 64 KiB SRAM |

There is no child partition because this product is statically an End Device.
The board's one flash-controller token is split into two type-distinguished,
bounds-checked views. The plug state uses the same `StateLog` as the TLSR8258
products.
The security journal is the shared EFR32 two-sector journal from the core
branch.

## Button and commissioning

The control interrupt debounces the button and maps each completed gesture with
the pure, host-tested `zigbee_plug_controller::button_action`:

| Gesture | Fault latched | Action |
|---|---|---|
| hold for 4 s | any | `FactoryReset` |
| short press | yes | `ClearTrip` |
| short press | no | `ToggleRelay` |

The button always switches the load, whether the plug is paired, unpaired, or
still searching. The interrupt never touches Zigbee state: `FactoryReset` opens
the relay, holds it open, and leaves a request that `PlugCore::step` takes.

Commissioning follows the shared router frontend:

- first power-up of a never-commissioned plug steers without a press, the
  common smart-plug pairing flow;
- a coordinator Leave/Remove or a network-requested reset makes the plug
  factory-new. It then waits for the 4 s hold and shows
  `NetworkStatus::Offline` (LED dark) instead of the router's generic
  "starting" status, so a removed plug stays visibly idle and off the air;
- the 4 s hold uses the core's urgent reset-and-recommission path and steers
  immediately, matching the core nRF52840 router reference. The core exposes
  no reset-then-wait operation, and a user holding the button intends to
  re-pair.

## Reset and erase ordering

An urgent four-second local reset is handled before an already-due network
retry:

1. set the ZCL/local desired state to Off and synchronously acknowledge the
   physical relay is Off;
2. store relay Off, the default start-up setting and the energy;
3. reset the security state to a credential-free record while preserving the
   global and Trust Center outgoing-counter upper bounds;
4. on `PlugRouterApp`, durably replace the child table with an empty snapshot;
   `AlwaysOnEndDevicePlugApp` has no child store;
5. schedule immediate recommissioning;
6. enter fresh steering only on a subsequent application step.

If that store fails, security reset, child clear, and steering
do not start. If security or child persistence fails, steering is not entered.
Both firmware roots treat the returned error as fatal and force the relay output
inactive. The TLSR8258 plugs then restart with the relay open; see
[`safety.md`](safety.md#watchdog).

The erase rules follow from that ordering:

- never implement factory reset as a raw erase of the security journal;
  preserving counter bounds prevents key/counter reuse after power loss;
- never erase the child journal as a substitute for an explicit empty durable
  snapshot;
- never erase the application source sector before a replacement record is
  committed in the other sector;
- never erase an EFR32 bootloader region or a TLSR8258 factory/read-only region;
- never full-chip erase a device without first preserving all identity,
  calibration, and rollback-required data.

## Fail-safe output behavior

Every board configures the relay inactive before enabling its output driver.
On TLSR8258 this is the first action of the firmware, before clock setup.
For BRD4181A, the HAL clears the PC3 latch before changing the pin to
push-pull. For TLSR8258 boards, the board writes the relay's inactive level
before setting output-enable.

Before local-control ownership is initialized, startup failures reset or halt
with the board latch inactive. After initialization, a runtime/persistence
error enters the platform fault path: relay Off, fault LED On, and no further
application progress. A persisted `Previous` startup state is applied only
after storage restore and controller/ZCL startup policy have run.

These are source, host-test, and build properties. Actual pin waveforms,
brownout/reset behavior, relay hardware, and mains safety still require HIL
and electrical validation.

## Core revision

Every manifest pins the same immutable core commit,
[`f23c5dd`](https://github.com/faronov/zigbee-rs/tree/f23c5dd2c9b593df7303751a8bf2d62a52ad37ce),
except `firmware/tuya-return`. That loader keeps the core and the board crate it was
rehearsed with, because only that image may be sent; a new HAL changes its bytes even
where the loader does not use what is new.
The build helper also takes the static stack tool from that checkout, so the
gate always matches the pinned core.

### Before the next core update

**1. The end after an error: relay open, then the pause, then the reset.**

From zigbee-rs#211 on, `fatal` of the core's router applications turns the
receiver off, waits 30 seconds and then resets the chip. The application loop
does not run in that time.

This firmware does not call it. `drive` in `firmware/tlsr8258-plug/src/app.rs` ends
at the first error, and `local_control::stop` opens the relay, waits until the
stored permit is withdrawn, and lets the watchdog restart the chip after 4 s.

- **Keep that order.** `fatal` must not run before the relay is open and the permit
  is withdrawn. And not as the products are built now: they pass `NoSupervisor`,
  whose `reset` never resets.
- **Take over the pause.** A fault that lasts restarts the plug every few seconds
  today, and each start writes to the flash. Wait 30 s after the relay is open and
  the permit is withdrawn. The control interrupt keeps running, so protection,
  LED and watchdog go on; with the relay open it stops feeding only after 180 s without
  the main loop.
- **Host test for the order:** relay open and permit withdrawn, then the pause, then
  exactly one reset. During the pause no press, no command and no reading closes
  the relay. If the flash refuses the withdrawal, the relay is open all the same and
  the watchdog ends it. The order lives in the firmware crate now, where no host
  test reaches it, so it has to move first.
- **The relay after that restart: it stays open, with any start-up setting,** and the
  third such restart without an hour of healthy running latches a fault. This is the
  rule of today ("Restart after a fatal error, with any setting" in
  [safety.md](safety.md#fail-safe-relay-behavior)); the pause does not change it.
- **Which reset:** the rule rests on the retained mark in the analog registers `0x3a`
  and `0x3b`. The datasheet says that they survive the watchdog and the software
  reset. Only the watchdog reset was seen on a chip. Until the software reset was
  too, end with the watchdog.

The EFR32 proof halts after an error, with the relay output off. It has no watchdog.

**2. Radio changes that come with it.** zigbee-rs#209: a frame received after a clear
channel check makes that check old. zigbee-rs#207: the order of a poll's frames;
the receive queue keeps seven frames instead of eight. Neither ran on a TLSR8258 yet.

**3. Measure again:** RAM (424 B are left; the agreed limit is 400 B), the stack gate, and
whether the plug still reads what the pinned core stored (zigbee-rs#197 touches the
stored network keys).
