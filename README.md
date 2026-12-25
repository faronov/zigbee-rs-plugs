# zigbee-rs-plugs

> [!WARNING]
> **Experimental: do not connect a plug running this firmware to mains power.**
> It has never run in a plug. A test build ran on one bare TLSR8258 module at
> 3.3 V, without a meter: the relay output never switched on, and the current and
> voltage protection has only been tested in simulation. Use it only on an opened
> plug, disconnected from mains, on an isolated 3.3 V bench supply. See
> [what ran and what did not](docs/safety.md#what-ran-on-hardware).

Pure-Rust, heap-free smart-plug products built on
[`zigbee-rs@f23c5dd`](https://github.com/faronov/zigbee-rs/tree/f23c5dd2c9b593df7303751a8bf2d62a52ad37ce).

The repository is the plug side of the core's cross-platform application
model. It keeps application/profile behavior, product policy,
physical board resources, and chip HAL mechanisms separate:

```text
plug profile + shared plug behavior
        |
plug-router-app
        |
router-app + zigbee-runtime
        |
product policy/storage + board resources + platform MAC/HAL
```

## Cross-platform application model

[`plug-router-app`](apps/plug-router/) contains the shared smart-plug lifecycle:
relay and OnOff reconciliation, 100 ms On/Off processing, network-status
mapping, and relay-off factory-reset ordering. Protection, relay, restart,
stored state, button and watchdog policy live in
[`plug-core`](plug-core/) and [`plug-controller`](plug-controller/) and run in
the platform's control interrupt, independent of Zigbee.

- `PlugRouterApp` composes that behavior with
  `router_app::ParentRouterApp`. It requires a parent-capable MAC and a durable
  child-table store. The TLSR8258 products use this path.
- `AlwaysOnEndDevicePlugApp` composes the same private behavior core with
  `router_app::AlwaysOnEndDeviceApp`. The EFR32 proof uses this path: a
  conformant receiver-on End Device that compiles without
  `zigbee-runtime/router` and makes no routing or child-service claim.

Firmware `main.rs` files are composition roots only. Board crates own fitted
pins and exclusive peripheral/storage tokens. Product crates own identity,
flash layout, protection limits, the board they run on, and deployment
constraints.

See [docs/architecture.md](docs/architecture.md) for the complete ownership,
persistence, and reset model.

## Button behavior

All plug products share one button policy, implemented in
`zigbee_plug_controller::button_action` and covered by host tests:

- **short press:** toggle the relay and report OnOff, paired or not;
- **short press, fault latched:** clear the fault; the relay stays off;
- **hold for 4 s:** relay Off, factory reset, then pairing.

A never-commissioned plug starts pairing by itself on power-up. After a
coordinator Leave/Remove the plug stays dark until the button is held. Details:
[architecture](docs/architecture.md#button-and-commissioning).

## Validation status

| Target | Role | Validation reached | Not proven |
|---|---|---|---|
| Two TLSR8258 plug products | Child-capable parent `Router` | Host tests plus tc32 compile, link, layout, symbol, AES-backend, static-stack, and size gates; a test build ran on one module at 3.3 V ([details](docs/safety.md#what-ran-on-hardware)) | Meter, protection, a closed relay, mains, real power cuts, any plug |
| EFR32MG21 BRD4181A proof | Always-on `EndDevice`, no routing/children | Host tests plus locked ARM release build and ELF/source/layout verifier | GPIO, flash, radio, commissioning, reset, safety, metering, or long-duration behavior on hardware |

The EFR32 target is a **relay-only portability proof**. Its PC3/EXP10 signal is
only a low-voltage logic output, and its meter supplies labeled synthetic
zero-load data. It is not a mains-switching or metering implementation.

Both TLSR8258 images are a Green Power Proxy Basic: the core declares endpoint
242, and the Proxy Table survives a power cut. Bindings and groups do not yet.
The router tables keep their full size. See the
[RAM budget](firmware/tlsr8258-plug/README.md#ram-budget-and-green-power).

[docs/safety.md](docs/safety.md#minimum-behaviour) lists which safety behaviour
is implemented, which differs from the stock firmware, and which is missing.

CI artifacts are experimental build evidence, not release images. No image in
this repository is hardware-qualified, and no OTA image is published.

## Product targets

| Feature | Stock identity | Board/meter | Flash |
|---|---|---|---:|
| `tz3000-w0qqde0g` | `_TZ3000_w0qqde0g` / `TS011F` | TS011F PC2 relay, BL0942 UART | 1 MiB |
| `tz3000-gjnozsaz-1m` | `_TZ3000_gjnozsaz` / `TS011F` | TS011F PC2 relay, BL0942 UART | 1 MiB |

Four more products are described but disabled, each for a stated reason:
[hardware catalog](docs/hardware.md#tlsr8258-product-matrix).

The firmware reports `Zigbee-RS` / `TS011F-w0qqde0g` or `TS011F-gjnozsaz`, not
the stock pair. Hubs match the stock pair to Tuya's own attributes and functions,
which this firmware does not have. With its own names the plug needs no quirk or
converter; what it does after a power cut is the standard
[start-up setting](docs/safety.md#the-start-up-setting).

`_TZ3000_gjnozsaz` exists with two flash geometries. A model or manufacturer
string alone is not sufficient to select a safe image. Exact build commands,
current measured sizes, partition constraints, and hardware gates are in
[`firmware/tlsr8258-plug/README.md`](firmware/tlsr8258-plug/README.md).

## Repository layout

```text
apps/plug-router/       shared cross-platform router plug application
drivers/                metering-chip protocols and conversion
plug-core/              safety guard, limits, and clocks
plug-controller/        control service: relay, button, LED, and watchdog policy
zigbee-plug-profile/    reusable Smart Plug endpoint and ZCL mapping
boards/                 fitted pins and exclusive physical resources
products/               identity, policy, storage, and memory layout
plug-storage/           TLSR8258 child/app/security partition mechanisms
firmware/               platform composition roots
tools/tuya-ota/         OTA file for a stock Tuya plug, and its simulation
link/                   canonical TLSR8258 linker scripts
scripts/                build and post-link validation helpers
docs/                   architecture, hardware, evidence, and safety
```

## Development checkout

The manifests pin every core/HAL dependency to immutable `zigbee-rs` commit
[`f23c5dd2c9b593df7303751a8bf2d62a52ad37ce`](https://github.com/faronov/zigbee-rs/commit/f23c5dd2c9b593df7303751a8bf2d62a52ad37ce).
Cargo fetches that revision directly; an adjacent core checkout is not
required. Only `firmware/tuya-return` stays at the revisions it was rehearsed with.

The workspace and EFR proof use Rust `1.98.0` from `rust-toolchain.toml`:

```bash
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo build --workspace --release --locked
cargo test --workspace --locked
cargo test -p plug-router-app --features router --locked
cargo test -p plug-router-app --features green-power --test green_power --test green_power_journal --locked
cargo clippy --workspace --all-targets --locked -- \
  -D warnings -A clippy::chunks-exact-to-as-chunks
cargo doc --workspace --no-deps --locked
```

The two firmware roots are validated separately:

- TLSR8258: use `scripts/tlsr8258-firmware.sh`; see the
  [firmware README](firmware/tlsr8258-plug/README.md).
- EFR32 proof:

  ```bash
  cd firmware/plug-efr32-proof
  cargo build --release --locked
  python3 tools/verify-proof.py \
    target/thumbv8m.main-none-eabihf/release/plug-efr32-proof
  arm-none-eabi-size \
    target/thumbv8m.main-none-eabihf/release/plug-efr32-proof
  ```

Development links in these documents intentionally target the reviewed
[`f23c5dd`](https://github.com/faronov/zigbee-rs/tree/f23c5dd2c9b593df7303751a8bf2d62a52ad37ce)
core revision.
Read [docs/safety.md](docs/safety.md) before connecting any programmer or
load. Hardware and protocol provenance is listed in
[docs/sources.md](docs/sources.md).
