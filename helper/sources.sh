#!/bin/sh
# Prints the SHA-256 of the sources the helper's image is built from: one
# "<hash>  <path>" line per file, sorted by path, then the hash of those
# lines. helper/build.sh records it next to the image; tool/src/tree.rs
# computes the same from the same list (HELPER there), for tool/build.rs and
# for prime, and a test in tool checks that the two agree.
#
# The list is everything that goes into the image. Left out: files and
# folders whose names start with a dot (.DS_Store), and the image and its
# record (helper/prime-helper.imx*).
set -e
# A CDPATH could take the cd below to another folder of the same name.
unset CDPATH
cd "$(dirname "$0")/.."

sources=".cargo/config.toml Cargo.lock Cargo.toml build.rs helper macros memory.x
rust-toolchain.toml src tool/protocol/Cargo.toml tool/protocol/src tools/run.sh"
if command -v sha256sum > /dev/null; then
    sha256="sha256sum"
else
    sha256="shasum -a 256"
fi
# shellcheck disable=SC2086 # both lists are split on purpose
hash=$(find $sources -name '.*' -prune -o -name 'prime-helper.imx*' -prune -o \
    -type f -print | LC_ALL=C sort | tr '\n' '\0' | xargs -0 $sha256 | $sha256 |
    cut -d ' ' -f 1)
if [ ${#hash} -ne 64 ]; then
    echo "could not hash the helper's sources" >&2
    exit 1
fi
echo "$hash"
