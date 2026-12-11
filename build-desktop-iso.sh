#!/usr/bin/env bash
# Build the RustuxOS desktop ISO (Rustux kernel + vibeOS-derived desktop).
# Pulls the latest kernel AND userspace sources, builds the kernel, then
# packs the initrd/ESP and wraps them in a bootable hybrid ISO.
set -euo pipefail

RUSTUX="${RUSTUX:-/home/zorin/linux-rust}"
RUSTUXOS="$(cd "$(dirname "$0")" && pwd)"

cd "$RUSTUX"
echo "== pulling latest kernel sources =="
git pull --ff-only
echo "== building kernel =="
make -j8

cd "$RUSTUXOS"
echo "== pulling latest userspace sources =="
git pull --ff-only

echo "== building userspace + image + ISO =="
cargo xtask build
cargo xtask image
cargo xtask iso

sha256sum target/image/rustuxos-desktop.iso | tee target/image/rustuxos-desktop.iso.sha256
echo "done: $RUSTUXOS/target/image/rustuxos-desktop.iso"
