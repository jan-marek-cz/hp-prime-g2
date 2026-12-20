#!/bin/sh
# Installs `prime` (into ~/.cargo/bin, as `cargo install` does), built from
# nothing in a folder of its own, target/prime-install. Run it after any
# change to the sources, and after helper/build.sh:
#
#   sh tool/install.sh
#
# Only a `prime` installed so writes to the calculator's flash: cargo tells
# changed files by their times only, so a build that reuses older output
# (plain `cargo install`) could miss a file put back with an older time.
# tool/build.rs tells this build by PRIME_FRESH_INSTALL, the folder it is
# in, and stops it if cargo builds anywhere else. CARGO_BUILD_BUILD_DIR:
# there, whatever a cargo config says (build.build-dir). --locked: the
# dependencies of tool/Cargo.lock, which the tests ran with.
set -e
# A CDPATH could take the cd below to another folder of the same name.
unset CDPATH
cd "$(dirname "$0")/.."

dir="$(pwd -P)/target/prime-install"
rm -rf "$dir"
PRIME_FRESH_INSTALL="$dir" CARGO_BUILD_BUILD_DIR="$dir" \
    cargo install --locked --path tool --target-dir "$dir"
