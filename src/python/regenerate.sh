#!/bin/sh
# Generate the MicroPython sources in src/python/micropython from a MicroPython
# release and src/python/mpconfigport.h. Run it again after changing
# mpconfigport.h. Needs make, python3 and a C compiler.
#
#   src/python/regenerate.sh                  download MicroPython 1.29.0
#   src/python/regenerate.sh <micropython>    use this checkout instead
set -eu

version=1.29.0
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ $# -ge 1 ]; then
    top=$(cd "$1" && pwd)
else
    curl -fsSL "https://codeload.github.com/micropython/micropython/tar.gz/refs/tags/v$version" | tar xz -C "$work"
    top=$work/micropython-$version
fi

# MicroPython's embed port turns its core into plain C files.
mkdir "$work/build"
cp "$here/mpconfigport.h" "$work/build/"
printf 'MICROPYTHON_TOP = %s\ninclude $(MICROPYTHON_TOP)/ports/embed/embed.mk\n' "$top" > "$work/build/micropython_embed.mk"
make -C "$work/build" -f micropython_embed.mk

rm -rf "$here/micropython"
mv "$work/build/micropython_embed" "$here/micropython"
# The output goes through Rust instead, see mod.rs.
rm "$here/micropython/port/mphalport.c"
cp "$top/LICENSE" "$here/micropython/LICENSE"
echo "Done: $here/micropython"
