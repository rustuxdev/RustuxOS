#!/usr/bin/env bash
# Build the Rustux kernel terminal ISO (live shell + installer, no desktop).
# Pulls the latest kernel sources, then builds rustux-demo.iso via the
# kernel repo's own Makefile recipe (El Torito + isohybrid).
set -euo pipefail

RUSTUX="${RUSTUX:-/home/zorin/linux-rust}"

cd "$RUSTUX"
echo "== pulling latest kernel sources =="
git pull --ff-only

echo "== building rustux-demo.iso =="
make -j8 rustux-demo.iso

sha256sum rustux-demo.iso | tee rustux-demo.iso.sha256
echo "done: $RUSTUX/rustux-demo.iso"
