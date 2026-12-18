#!/bin/sh
# Builds the helper and copies its boot image to helper/prime-helper.imx, the
# file `prime` carries and starts on the calculator to read the NAND. Run it
# after changing the helper (or the framework, or tool/protocol), then rebuild
# `prime`, which embeds the image:
#
#   cargo install --path tool
#
# Needs the target once: rustup target add armv7a-none-eabihf
set -e
cd "$(dirname "$0")/.."
cargo build --release -p prime-helper
elf=${CARGO_TARGET_DIR:-target}/armv7a-none-eabihf/release/prime-helper
tools/run.sh --no-upload "$elf"
image=helper/prime-helper.imx
# `prime` only gets a new image when it is rebuilt, so say whether there is
# one: an old image in `prime` runs the old helper, without a warning.
if cmp -s "$elf.imx" "$image"; then
    echo "$image: unchanged, $(wc -c < "$image" | tr -d ' ') bytes"
else
    cp "$elf.imx" "$image"
    echo "$image: new, $(wc -c < "$image" | tr -d ' ') bytes"
    echo "now rebuild prime, which embeds it: cargo install --path tool"
fi
