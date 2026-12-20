#!/bin/sh
# Builds esc-check.img from main.rs: the machine code that `prime` adds to
# HP's boot program. After a change to main.rs, run this, then the tests of
# `prime` (they run the code), then tool/install.sh:
#
#   sh tool/esc-check/build.sh [OUTPUT]
#
# The address is where the code goes: CHECK_START in tool/src/esc.rs.
set -e
# A CDPATH could take the cd below to another folder of the same name.
unset CDPATH
cd "$(dirname "$0")"

out="${1:-esc-check.img}"
rustc --edition 2024 --target armv7a-none-eabihf -C opt-level=s -C panic=abort \
    -C link-arg=-Ttext=0x80001000 -C link-arg=--oformat=binary main.rs -o "$out"
# The linker makes a program of it, but this is data.
chmod -x "$out"
