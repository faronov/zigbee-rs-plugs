# `tlsr8258-plug` firmware

`no_std`/`no_main` TLSR8258 smart-plug firmware with exactly one compile-time
product feature.

**Experimental:** every product compiles, links, and passes the repository's
post-link gates. No image from this crate has run in a plug. A test build ran on
one bare TLSR8258 module at 3.3 V, without meter and relay; see
[what ran and what did not](../../docs/safety.md#what-ran-on-hardware). The build
helper has no flashing command.

## Shared application composition

The firmware modules are composition roots, not separate applications:

```text
selected product identity/layout/storage/limits
  + selected board pins/resources
  + control interrupt: BL0942 link, ControlService, watchdog
  + TelinkRouterMac and PersistentChildren
  + plug_router_app::PlugRouterApp
```

`src/local_control.rs` is the 10 ms control interrupt. It drives the hardware
around the shared `zigbee_plug_controller::ControlService`: meter link,
protection, relay, button, LED and watchdog. `PlugRouterApp` owns
clusters, resets, and the finite network-step lifecycle. `src/app.rs` is the
one composition root. All products use
`router_app::ParentRouterApp`, the typed `zigbee_runtime::role::Router`, and a
durable child-table journal.

The private shared core is also used by the EFR32 proof through
`AlwaysOnEndDevicePlugApp`; that proof selects a conformant receiver-on
`EndDevice` with the routing feature compiled out, while the TLSR8258 products
explicitly enable parent capability.

## Required core revision and toolchain

The manifests fetch the core crates from immutable `zigbee-rs` revision
[`8ecde59ea266b2c819bb705d2f7dab9aee805b8b`](https://github.com/faronov/zigbee-rs/tree/8ecde59ea266b2c819bb705d2f7dab9aee805b8b);
no adjacent checkout is required.

Firmware builds require the modern-tc32
[`tc32-1.98.1-20261003-31a272`](https://github.com/modern-tc32/rust/releases/tag/tc32-1.98.1-20261003-31a272)
toolchain, the same release the pinned zigbee-rs core's tc32 CI uses. It
reports `rustc 1.98.1-dev` and LLVM 23.1.2. CI caches the release archive and
re-verifies its SHA-256
`d72e68cfb7490583911323c358fd9dcc760baaa7ebdf1145cdc7208bae6b931b` on every
run, including cache hits. `.cargo/config.toml` enables LLVM tail merging
(`-enable-tail-merge=true`), matching the core's TLSR8258 router example.

Install it at the default path:

```text
.toolchains/tc32-1.98.1-20261003-31a272/
```

or set `TC32_TOOLCHAIN` to another installation root. The helper uses that
toolchain's `cargo`, `llvm-nm`, `llvm-objcopy`, and `llvm-objdump`, plus
`python3` for the static stack gate.

## Product features

Exactly one feature is required. Zero or two features fail at compile time.

| Feature | Stock identity | Board/meter | Layout | Factory/read-only | Stock OTA catalog |
|---|---|---|---:|---|---|
| `tz3000-w0qqde0g` | `_TZ3000_w0qqde0g` / `TS011F` | TS011F PC2 / BL0942 | 1 MiB | `0xFE000..0x100000` | `0x1141` / `0xD3A3` |
| `tz3000-gjnozsaz-1m` | `_TZ3000_gjnozsaz` / `TS011F` | TS011F PC2 / BL0942 | 1 MiB | `0xFE000..0x100000` | `0x1141` / `0xD3A3` |

Four more products are described but **disabled**: no image can be built. The
reasons are in their crates and in the
[hardware catalog](../../docs/hardware.md#tlsr8258-product-matrix).

`_TZ3000_gjnozsaz` also exists as a CoolKit unit with 512 KiB flash. Never
select an image from the string alone.
The OTA values are stock catalog metadata only; this firmware does not
advertise or consume them, and OTA remains disabled.

## Exact build commands

Run from the repository root:

```bash
scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 1m \
  tz3000-w0qqde0g

scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 1m \
  tz3000-gjnozsaz-1m
```

For compile-only validation, replace `build` with `check`; the other four
arguments must remain explicit and geometry-correct.

`build` performs a locked release `cargo rustc`, converts the ELF to `.bin`,
checks the linker/RAM/cache/stack/RF-DMA layout, checks linked
role/child/AES symbols, runs the static stack gate
(`scripts/tlsr8258-stack-gate.args`) with the pinned core's own tool, and
writes `tlsr8258-plug.size.json`. It never flashes hardware.

## Flash partitions and constraints

The products reserve:

| Range | Purpose |
|---|---|
| `0x00000..0x64000` | firmware image budget |
| `0x64000..0x6C000` | plug state: relay, fault, start-up setting, energy; eight sectors |
| `0x6C000..0x6E000` | reserved: APS bindings, groups, application link keys |
| `0x6E000..0x70000` | durable Green Power Proxy Table |
| `0x70000..0x72000` | durable child-table journal |
| `0x72000..0x74000` | not used |
| `0x74000..0x76000` | credentials and crash-safe frame-counter bounds |

The binary must end **strictly before** `0x64000` (409,600 bytes). The linker
and build helper both enforce that boundary.

On 1 MiB parts, `0xD8000..0xFE000` holds the stock network storage, pin
configuration and factory credentials. No accessor exists for it. Unlisted
gaps and the geometry-specific factory regions are not spare application
flash.

Each board creates one `OnboardFlash` token. The composition root consumes it
once and opens disjoint stores over the selected product's layout.

**These images are for a wired installation only.** They link at address 0 and
replace the stock bootloader.

## Current measured builds

Local measurements of 2026-12-28 with zigbee-rs core `8ecde59`,
`tc32-1.98.1-20261003-31a272` and LLVM tail merging. Every entry passed all
gates. They are build evidence, not release identifiers or hardware proof.

| Product | Image | Headroom to `0x64000` | RAM code | Static RAM | RAM left above the 4 KiB gap |
|---|---:|---:|---:|---:|---:|
| `tz3000-w0qqde0g` | 341,272 B | 68,328 B | 3,412 B | 38,512 B | **1,360 B** |
| `tz3000-gjnozsaz-1m` | 341,272 B | 68,328 B | 3,412 B | 38,512 B | **1,360 B** |

Static RAM counts from `0x840000` and includes the RAM code, the 2,304 B
instruction cache, all long-lived objects and the radio DMA buffers. Above it
follow the mandatory 4 KiB gap, the 64 B guard, the 20 KiB stack and the 1 KiB
interrupt stack.

The generated `*.size.json` of a build, with its SHA-256, is the source of
truth for that artifact.

## RAM budget and Green Power

RAM is the tight resource, not flash. All images keep the core's full router
tables: 32 neighbours including children, 32 routes, 8 held frames for
sleepy children.

Both images are a Green Power Proxy Basic on endpoint 242 and keep the Proxy
Table in flash. A change counts only
[once it is stored](../../docs/safety.md#flash-and-the-control-interrupt).
Bindings and groups are not stored yet: that needs about 1.4 KB, more than is left.

Two choices make room without touching the router tables:

- the local endpoint tables hold two endpoints (`compact-endpoints`), the plug
  and Green Power;
- the plug has its own Electrical Measurement cluster (`PlugElectrical`) with
  only the attributes it measures. That saves 560 B, and clients no longer see
  DC values, reactive and apparent power or a power factor that are always 0,
  or a fixed 50 Hz.

The stack, the guard and the 4 KiB gap are safety margins, not a reserve.
Shrinking the router would cost:

| Saving | Costs |
|---|---|
| 32 B | one of 32 neighbour/child entries |
| 18 B | one of 32 routes, with its bookkeeping |
| 144 B | one of 8 frames held for sleepy children |

## Button behavior

| Gesture (30 ms debounce) | Plug state | Action |
|---|---|---|
| short press | a fault is latched | clear it; the relay stays off |
| short press | any other, paired or not | toggle the relay; ZCL OnOff follows and is reported |
| hold for 4 s | any | relay Off, factory reset, then pairing |

Network state at power-up and after a Leave:

- a never-commissioned plug starts pairing by itself on power-up;
- a commissioned plug resumes its network and does not search;
- after a coordinator Leave/Remove or a network-requested reset, the plug
  becomes factory-new, keeps the LED dark, and does not search until the button
  is held for 4 s. This keeps a deliberately removed plug off the air.

The LED blinks while searching or joining, follows the relay once joined, and
is solid while a fault is latched or the meter does not answer.

## Reset and persistence behavior

The shared app handles a four-second local reset before any already-due retry:

1. the interrupt opens the relay and refuses every On until the reset is done;
2. store relay Off, a latched fault, the default start-up setting and the energy;
3. write credential-free security state while preserving global/TCLK counter
   upper bounds;
4. write an empty durable child table;
5. schedule immediate recommissioning;
6. begin steering on the next application step.

If that store fails, the plug stops before security reset, child clear, or
steering. Any later persistence/network error enters the firmware fault path:
relay Off, fault LED On, and no further application progress.

[docs/safety.md](../../docs/safety.md#fail-safe-relay-behavior) lists what the relay
does in every situation, also after a restart.

Do not raw-erase `0x74000..0x76000` during factory reset. After a stock-to-Rust
migration, remove the coordinator's old entry before first Rust commissioning
if it retains the same factory EUI-64 and a higher replay floor. Once Rust has
commissioned, preserve the security journal so counter bounds are never
reused.

The child journal is separate because its larger, lower-frequency snapshots
must not enlarge every security-counter reservation. Records are bound to the
network extended PAN ID; corrupt or foreign child state is replaced with an
empty durable snapshot before parent service.

## Hardware and security gates

The linked-image gate proves that every product image contains:

- TLSR8258 `HardwareAes128` and `install_aes_engine`;
- typed `zigbee_runtime::role::Router`;
- the parent/child-serving path, `ChildTableJournal` and `GpProxyJournal`.

`scripts/tlsr8258-firmware.sh` also fails the build if the SRAM-resident flash
routines call into flash, if less than 4 KiB separates static RAM from the
stack guard, or if a statically analyzed call chain outgrows its budget. The
worst chain is 12,104 B of the 20,480 B stack, and 580 B of the 1 KiB interrupt
stack, including the flash voltage guard. This is a static bound. On a module
without a meter 10,720 B and 516 B were used in 6.5 hours, with the earlier core
`f23c5dd`, whose static bound was 13,848 B and 572 B.

It proves that the image omits:

- RustCrypto software AES;
- `RamChildTableStore`;
- `EndDevice`, forwarding-only `RelayRouter`, and End Device Timeout client
  code.

The board resources also reserve PC5 plus ADC for the geometry-aware Zbit
flash-voltage guard. Startup fails closed if the declared capacity, JEDEC
geometry, ADC calibration, hardware AES installation, storage construction,
or factory identity path fails.

These hardware gates are open for both products. The run on a module closes none
of them for a plug; it covers parts of 3 and 5 to 8, without a load:

1. preserve and inspect the exact stock flash;
2. verify live JEDEC geometry and PC5's electrical connection;
3. prove inactive-at-boot relay behavior, LED, button, four-second reset, and
   local control during scan/retry/rejoin;
4. prove the BL0942 link, its plausibility checks and its calibration against a
   known load;
5. capture commissioning, parent/child service, ZDO interview, commands, and
   reporting;
6. prove the watchdog: a stopped main loop and a stopped control interrupt must
   both end in a restart, the scratch registers must survive it, and `0x72` bit 0
   must tell it from a power cycle;
7. measure the control interrupt's run time and the radio's ACK turnaround with
   it. The peers' tolerance is about 30 us; an ACK that a tick delays further
   is lost and the frame is sent again. Measure it also while it stores an
   inhibit. Paint both stacks;
8. power-cycle through plug-state, child, and security journal writes and
   rollover without counter reuse, and compare every start with the table in
   docs/safety.md;
9. test fault/reset/brownout behavior without a mains load first;
10. keep OTA disabled until each product has verified image identity, staging,
   verification, activation, rollback, and persistence-retention policy.

`.github/workflows/build-tc32.yml` builds both products and uploads
experimental ELF, BIN, and size JSON artifacts for 30 days. It has no flash
job.
