#!/usr/bin/env bash
# Side-by-side release benchmark for VKing vs virt-manager on CachyOS / Linux.
# Measures:
#   - Start-to-usable-VM-list latency (5 runs)
#   - Resident memory (VmRSS) with no VM screen open
#   - Hidden/idle CPU % over 10s
#
# Run on your CachyOS machine with a Wayland/Hyprland session active.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
URI="${1:-qemu:///system}"

cd "${SCRIPT_DIR}"
echo "[bench] building release binary..."
cargo build --release --bin vking

BIN="${SCRIPT_DIR}/target/release/vking"
echo
echo "=== VKing release startup & RSS (${URI}, 5 runs) ==="
for i in 1 2 3 4 5; do
    "${BIN}" --uri "${URI}" --bench-startup 2>/dev/null | grep '^BENCH ' || true
done

if command -v virt-manager >/dev/null 2>&1; then
    echo
    echo "=== virt-manager baseline RSS (if running) ==="
    ps -C virt-manager -o pid,rss,pcpu,comm --no-headers 2>/dev/null \
        | awk '{printf "virt-manager pid=%s rss_mb=%.1f cpu=%.1f%%\n", $1, $2/1024.0, $3}' || true
else
    echo
    echo "[bench] virt-manager not installed; install virt-manager to collect side-by-side baseline."
fi

echo
echo "=== Display DMABUF / FPS / CPU probe ==="
echo "To record live DMABUF vs SHM, FPS, and CPU % on a running Linux guest, run:"
echo "  cd step0-probe && cargo run --release -- --iso /path/to/linux-live.iso"
