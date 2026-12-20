#!/bin/sh
# Builds the helper and copies its boot image to helper/prime-helper.imx, the
# file `prime` carries and starts on the calculator to read and write the
# NAND. Run it after changing the helper (or the framework, or tool/protocol),
# then install `prime` again, which embeds the image:
#
#   sh tool/install.sh
#
# Next to the image it writes helper/prime-helper.imx.sources: the SHA-256 of
# the sources it was built from (helper/sources.sh), and the image's own.
# tool/build.rs computes both again, and a release build of `prime` stops
# while either differs, so that it never embeds a helper older than its
# sources. The helper itself reports the start of the first hash as its
# build ID (`Info::build` in tool/protocol), and `prime` uses no helper with
# another one.
#
# The build starts from nothing, in a folder of its own: cargo tells changed
# files by their times only, so a build that reuses older output could miss
# a file put back with an older time. CARGO_BUILD_BUILD_DIR: all of it there,
# whatever a cargo config says (build.build-dir), as in tool/install.sh.
#
# Needs the target once: rustup target add armv7a-none-eabihf
set -e
# A CDPATH could take the cd below to another folder of the same name.
unset CDPATH
cd "$(dirname "$0")/.."

if command -v sha256sum > /dev/null; then
    sha256="sha256sum"
else
    sha256="shasum -a 256"
fi
hash=$(sh helper/sources.sh)

dir=target/prime-helper-image
rm -rf "$dir"
PRIME_HELPER_SOURCES="$hash" CARGO_BUILD_BUILD_DIR="$dir" \
    cargo build --release -p prime-helper --target-dir "$dir"
elf=$dir/armv7a-none-eabihf/release/prime-helper
tools/run.sh --no-upload "$elf"
# The build can change Cargo.lock, and a file can change meanwhile: then the
# image is not one of the sources hashed before.
if [ "$(sh helper/sources.sh)" != "$hash" ]; then
    echo "the helper's sources changed during the build (Cargo.lock?): run helper/build.sh again" >&2
    exit 1
fi

image=helper/prime-helper.imx
# `prime` only gets a new image when it is rebuilt, so say whether there is
# one: an old image in `prime` runs the old helper.
if cmp -s "$elf.imx" "$image"; then
    echo "$image: unchanged, $(wc -c < "$image" | tr -d ' ') bytes"
else
    cp "$elf.imx" "$image"
    echo "$image: new, $(wc -c < "$image" | tr -d ' ') bytes"
fi
{
    echo "$hash"
    $sha256 < "$image" | cut -d ' ' -f 1
} > "$image.sources"
echo "now install prime again, which embeds it and checks the record: sh tool/install.sh"
