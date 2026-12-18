#!/bin/sh
# Builds mem32 and copies it to mem32.elf, the file `prime` carries (see
# tool/src/uuu.rs). Run it after changing src/main.rs, then rebuild `prime`.
# Needs the target once: rustup target add armv7a-none-eabihf
set -e
cd "$(dirname "$0")"
cargo build --release
cp target/armv7a-none-eabihf/release/mem32 mem32.elf
ls -l mem32.elf
