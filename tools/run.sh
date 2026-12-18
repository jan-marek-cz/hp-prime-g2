#!/bin/sh
# Convert an ELF file to an .imx boot image and start it on the calculator.
#
#   tools/run.sh <elf>            convert and upload (this is the cargo runner)
#   tools/run.sh --no-upload <elf>  only convert
#
# The image runs from RAM. Nothing is ever written to the calculator's flash.
set -eu

upload=yes
if [ "$1" = "--no-upload" ]; then
    upload=no
    shift
fi
elf=$1
imx=$elf.imx

# llvm-objcopy comes with rustup's llvm-tools component.
host=$(rustc -vV | sed -n 's/^host: //p')
objcopy=$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-objcopy

# The boot header is part of the ELF (src/boot.rs), so this is all it takes.
"$objcopy" -O binary "$elf" "$imx"
echo "Boot image: $imx ($(wc -c < "$imx" | tr -d ' ') bytes)"

[ $upload = yes ] || exit 0
if ! command -v uuu > /dev/null; then
    echo "uuu is not installed, see README.md" >&2
    exit 1
fi
# macOS claims the calculator with its HID driver, and only root may take the
# device over. Without sudo: "detach kernel driver failure (-3)".
sudo=
if [ "$(uname)" = Darwin ] && [ "$(id -u)" != 0 ]; then
    sudo=sudo
    echo "macOS needs root for this USB device, sudo may ask for your password."
fi
echo "Waiting for the calculator in recovery mode (USB 15a2:0080)."
echo "If the upload fails, put the calculator into recovery mode again (README.md) and try again."
exec $sudo "$(command -v uuu)" SDP: boot -f "$imx"
