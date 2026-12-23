# `tlsr8258-plug` firmware

`no_std`/`no_main` TLSR8258 smart-plug firmware with exactly one compile-time
product feature.

**Experimental:** every product compiles, links, and passes the repository's
post-link gates. No image from this crate has run on physical TLSR8258 plug
hardware. The build helper has no flashing command.

## Shared application composition

The firmware modules are composition roots, not separate applications:

```text
selected product identity/layout/storage
  + selected board pins/resources
  + TelinkRouterMac and PersistentChildren
  + BL0942 or BL0937 MeterService
  + TlsrLocalControl and TlsrClock
  + plug_router_app::PlugRouterApp
```

`PlugRouterApp` owns the common relay/protection, local-control, metering,
checkpoint, reset, and finite network-step lifecycle. `src/app.rs` is the
one composition root; the BL0942 and BL0937 files only drive their fitted
meter. All products use
`router_app::ParentRouterApp`, the typed `zigbee_runtime::role::Router`, and a
durable child-table journal.

The private shared core is also used by the EFR32 proof through
`AlwaysOnEndDevicePlugApp`; that proof selects a conformant receiver-on
`EndDevice` with the routing feature compiled out, while all six TLSR8258
products explicitly enable parent capability.

## Required core revision and toolchain

The manifests fetch the core crates from immutable `zigbee-rs` revision
[`e44b931d4fe9c3457bf9e17674ed7806c415fc66`](https://github.com/faronov/zigbee-rs/tree/e44b931d4fe9c3457bf9e17674ed7806c415fc66);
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

## Six product features

Exactly one feature is required. Zero or multiple features fail at compile
time.

| Feature | Product crate identity | Board/meter | Layout | Factory/read-only | Stock OTA catalog |
|---|---|---|---:|---|---|
| `tz3000-gjnozsaz-1m` | `_TZ3000_gjnozsaz` / `TS011F`, documented | TS011F PC2 / BL0942 | 1 MiB | `0xFE000..0x100000` | `0x1141` / `0xD3A3` |
| `tz3000-gjnozsaz-512k` | `_TZ3000_gjnozsaz` / `TS011F`, experimental | TS011F PC2 / BL0942 | 512 KiB | `0x76000..0x78000` | `0x1286` / `0x0002` |
| `tz3000-w0qqde0g` | `_TZ3000_w0qqde0g` / `TS011F`, documented | TS011F PC2 / BL0942 | 1 MiB | `0xFE000..0x100000` | `0x1141` / `0xD3A3` |
| `tz3000-zloso4jk` | `_TZ3000_zloso4jk` / `TS011F`, documented | TS011F PC2 / BL0942 | 1 MiB | `0xFE000..0x100000` | `0x1141` / `0xD3A3` |
| `legacy-bl0937-pd6` | unknown manufacturer / `TS011F`, pin-map only | legacy PD6 / BL0937 | 1 MiB | `0xFE000..0x100000` | none |
| `zbeacon-ts011f-512k` | `Zbeacon` / `TS011F`, pin-map only | Zbeacon PD2 / BL0937 | 512 KiB | `0x76000..0x78000` | none |

The two `_TZ3000_gjnozsaz` products share a manufacturer/model identity but
not a flash geometry. Never select between them from the string alone.
The OTA values are stock catalog metadata only; this firmware does not
advertise or consume them, and OTA remains disabled.

## Exact build commands

Run from the repository root:

```bash
scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 1m \
  tz3000-gjnozsaz-1m

scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 512k \
  tz3000-gjnozsaz-512k

scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 1m \
  tz3000-w0qqde0g

scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 1m \
  tz3000-zloso4jk

scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 1m \
  legacy-bl0937-pd6

scripts/tlsr8258-firmware.sh build \
  firmware/tlsr8258-plug tlsr8258-plug 512k \
  zbeacon-ts011f-512k
```

For compile-only validation, replace `build` with `check`; the other four
arguments must remain explicit and geometry-correct.

`build` performs a locked release `cargo rustc`, converts the ELF to `.bin`,
checks the linker/RAM/cache/stack/RF-DMA layout, checks linked
role/child/AES symbols, runs the static stack gate
(`scripts/tlsr8258-stack-gate.args`) with the pinned core's own tool, and
writes `tlsr8258-plug.size.json`. It never flashes hardware.

## Flash partitions and constraints

All six products reserve:

| Range | Purpose |
|---|---|
| `0x00000..0x6C000` | firmware image budget |
| `0x6C000..0x6E000` | reserved: APS bindings, groups, application link keys |
| `0x6E000..0x70000` | reserved: Green Power Proxy Table |
| `0x70000..0x72000` | durable child-table journal |
| `0x72000..0x74000` | application-state log |
| `0x74000..0x76000` | credentials and crash-safe frame-counter bounds |

The binary must end **strictly before** `0x6C000` (442,368 bytes). The linker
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

Local measurements of 2026-12-23 with zigbee-rs core `e44b931`,
`tc32-1.98.1-20261003-31a272` and LLVM tail merging. Every entry passed all
gates. They are build evidence, not release identifiers or hardware proof.

| Product | Image | Headroom to `0x6C000` | RAM code | Static RAM | RAM left above the 4 KiB gap |
|---|---:|---:|---:|---:|---:|
| `tz3000-gjnozsaz-1m` | 305,752 B | 136,616 B | 3,264 B | 38,468 B | **1,404 B** |
| `tz3000-gjnozsaz-512k` | 305,752 B | 136,616 B | 3,268 B | 38,468 B | **1,404 B** |
| `tz3000-w0qqde0g` | 305,748 B | 136,620 B | 3,264 B | 38,468 B | **1,404 B** |
| `tz3000-zloso4jk` | 305,748 B | 136,620 B | 3,264 B | 38,468 B | **1,404 B** |
| `legacy-bl0937-pd6` | 307,692 B | 134,676 B | 3,268 B | 38,620 B | **1,252 B** |
| `zbeacon-ts011f-512k` | 307,956 B | 134,412 B | 3,272 B | 38,620 B | **1,252 B** |

Static RAM counts from `0x840000` and includes the RAM code, the 2,304 B
instruction cache, all long-lived objects and the radio DMA buffers. Above it
follow the mandatory 4 KiB gap, the 64 B guard, the 20 KiB stack and the 1 KiB
interrupt stack.

With the previous core pin `14ba6df` the images were 307,492 to 309,040 B.
They reserved a 16 KiB stack without a gap, a guard or a stack gate, and kept
the application and its root future on that stack.

The generated `*.size.json` of a build, with its SHA-256, is the source of
truth for that artifact.

## RAM budget and Green Power

RAM is the tight resource, not flash. All images keep the core's full router
tables: 32 neighbours including children, 32 routes, 8 held frames for
sleepy children.

Green Power (Proxy Basic on endpoint 242) is implemented and host-tested in
`plug-router-app/green-power`, but **does not fit at this core revision**:

| Configuration (full router tables) | BL0942 | BL0937 |
|---|---:|---:|
| as shipped, no Green Power | 1,404 B left | 1,252 B left |
| with Green Power | 956 B short | 1,108 B short |
| with Green Power and durable bindings | 2,540 B short | 2,692 B short |

The image itself would grow to about 331 KB, which fits.

Making room by shrinking the router would cost, per product:

| Saving | Costs |
|---|---|
| 40 B | one of 32 neighbour/child entries |
| 18 B | one of 32 routes, with its bookkeeping |
| 144 B | one of 8 frames held for sleepy children |

Green Power alone would therefore cost 24 to 28 of the 32 neighbour entries.
That is not worth it, and the stack, the guard and the 4 KiB gap are safety
margins. The room has to come from tables that hold nothing on a plug, in the
core: endpoint tables sized for eight endpoints, and journals that keep a
second copy of live tables. With both changed, Green Power and
durable bindings fit with 692 B (BL0942) and 540 B (BL0937) left, measured
against pending core changes.

## Button behavior

| Gesture (30 ms debounce) | Plug state | Action |
|---|---|---|
| short press | protection or meter trip latched | clear the trip; power returns only after a fresh safe meter sample |
| short press | commissioned, also while the network is unreachable | toggle the relay; the change is copied into ZCL OnOff and reported |
| short press | factory-new | request Network Steering; the LED starts blinking |
| hold for 4 s | any | relay Off, factory reset, then immediate Network Steering |

Network state at power-up and after a Leave follows zigbee-rs `e44b931`:

- a never-commissioned plug starts steering by itself on power-up;
- a commissioned plug resumes its network and does not steer;
- after a coordinator Leave/Remove or a network-requested reset, the plug
  becomes factory-new, keeps the LED dark, and does not search until a
  short press. This keeps a deliberately removed plug off the air.

The LED blinks while searching or joining, follows the relay once joined, and
is solid on a fault.

## Reset and persistence behavior

The shared app handles a four-second local reset before any already-due retry:

1. force logical relay Off and synchronously acknowledge physical relay Off;
2. checkpoint relay Off and accumulated energy in application NV;
3. write credential-free security state while preserving global/TCLK counter
   upper bounds;
4. write an empty durable child table;
5. schedule immediate recommissioning;
6. begin steering on the next application step.

An application checkpoint error stops before security reset, child clear, or
steering. Any later persistence/network error enters the firmware fault path:
relay Off, fault LED On, and no further application progress.

The relay is also held physically Off until the first safe meter sample.
Capture overflow or UART reset latches a meter fault immediately; missing or
stale samples latch after the shared 10-second health deadline. Timer1 owns a
sticky physical inhibit for those deadlines and the four-second reset, so
network scanning/rejoin cannot defer relay-off or clear it through ordinary
reconciliation. A local fault clear starts a fresh sample interlock rather
than restoring power directly.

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
- the parent/child-serving path and `ChildTableJournal`.

`scripts/tlsr8258-firmware.sh` also fails the build if the SRAM-resident flash
routines call into flash, if less than 4 KiB separates static RAM from the
stack guard, or if a statically analyzed call chain outgrows its budget. The
worst chain is 13,944 B of the 20,480 B stack. This is a static bound; no
stack-paint measurement exists.

It proves that the image omits:

- RustCrypto software AES;
- `RamChildTableStore`;
- `EndDevice`, forwarding-only `RelayRouter`, and End Device Timeout client
  code.

The board resources also reserve PC5 plus ADC for the geometry-aware Zbit
flash-voltage guard. Startup fails closed if the declared capacity, JEDEC
geometry, ADC calibration, hardware AES installation, storage construction,
or factory identity path fails.

These are still open hardware gates for every product:

1. preserve and inspect the exact stock flash;
2. verify live JEDEC geometry and PC5's electrical connection;
3. prove inactive-at-boot relay behavior, LED, button, four-second reset, and
   local control during scan/retry/rejoin;
4. prove BL0942 UART or BL0937 capture/calibration against a known load;
5. capture commissioning, parent/child service, ZDO interview, commands, and
   reporting;
6. prove the watchdog: a stopped main loop and a stopped service interrupt
   must both end with the relay off and a restart;
7. measure the radio's ACK turnaround with the 10 ms control interrupt and
   pulse capture running from flash, and paint the stack;
8. power-cycle through application, child, and security journal writes and
   rollover without counter reuse;
9. test fault/reset/brownout behavior without a mains load first;
10. keep OTA disabled until each product has verified image identity, staging,
   verification, activation, rollback, and persistence-retention policy.

`.github/workflows/build-tc32.yml` runs the six-command matrix and uploads
experimental ELF, BIN, and size JSON artifacts for 30 days. It has no flash
job.
