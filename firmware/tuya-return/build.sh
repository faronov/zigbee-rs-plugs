#!/usr/bin/env bash
# Build the first image for a stock Tuya plug: target/tuya-return.bin.
# TC32_TOOLCHAIN as for scripts/tlsr8258-firmware.sh. This never flashes or
# sends anything.
set -euo pipefail
cd "$(dirname "$0")"
TC32_TOOLCHAIN="${TC32_TOOLCHAIN:-$PWD/../../.toolchains/tc32-1.98.1-20261003-31a272}"
elf=target/tc32-unknown-none-elf/release/tuya-return

"$TC32_TOOLCHAIN/bin/cargo" build --release --locked
# The relay, the button, the meter and the radio have no code here.
if "$TC32_TOOLCHAIN/llvm/bin/llvm-nm" -C "$elf" | grep -Ei 'relay|uart|radio|button'; then
    echo "code that does not belong here" >&2
    exit 1
fi
"$TC32_TOOLCHAIN/llvm/bin/llvm-objcopy" -O binary -j .image "$elf" target/tuya-return.bin
echo "target/tuya-return.bin $(wc -c <target/tuya-return.bin) B"
