#!/usr/bin/env bash
# Hilbras Arx 24h soak. Builds the soak kernel, boots it in QEMU under the same
# hardware configuration as run-tests.sh, and requires zero fault markers.
set -u
cd "$(dirname "$0")"

DURATION="${SOAK_SECONDS:-86400}"
MIN_HEARTBEATS="${SOAK_MIN_HEARTBEATS:-10}"
KERNEL=target/x86_64-unknown-none/debug/arx-kernel
DISK="${ARX_SOAK_DISK:-/tmp/arx-blk.img}"
LOG="${SOAK_LOG:-.tmp/soak.log}"
mkdir -p .tmp

cargo build --features soak --target x86_64-unknown-none >/dev/null 2>&1 || exit 1
truncate -s 1M "$DISK"
rm -f "$LOG" "$LOG.clean"

start=$(date +%s)
timeout --signal=TERM --kill-after=30 "$DURATION" \
    stdbuf -o0 -e0 qemu-system-x86_64 \
        -kernel "$KERNEL" \
        -m 64M \
        -cpu qemu64,+smep,+smap \
        -smp 2 \
        -display none \
        -serial stdio \
        -no-reboot -net none \
        -device isa-debug-exit,iobase=0xf4,iosize=0x02 \
        -drive file="$DISK",format=raw,id=hd0,if=none \
        -device virtio-blk-pci,disable-modern=on,queue-size=128,drive=hd0 \
        >"$LOG" 2>&1
code=$?
end=$(date +%s)

sed 's/\r/\n/g' "$LOG" >"$LOG.clean"

fail=0
if [ "$code" -ne 124 ]; then
    echo "SOAK FAIL: QEMU exit $code (expected 124 after $DURATION s)"
    fail=1
fi

faults=$(awk '/KERNEL PANIC|TEST RESULT: FAIL|M7 soak (frame|heap|alloc|map|IPC|no scheduler|timer)|SOAK FAIL/ {print; found=1} END {exit !found}' "$LOG.clean" || true)
if [ -n "$faults" ]; then
    echo "SOAK FAIL: fault marker in log"
    echo "$faults"
    fail=1
fi

# Vector 0 is the intentional T6 #DE test; no later CPU exception is allowed.
exceptions=$(awk '/=== CPU EXCEPTION/ && $0 !~ /EXCEPTION 0/ {print}' "$LOG.clean")
if [ -n "$exceptions" ]; then
    echo "SOAK FAIL: unexpected CPU exception"
    echo "$exceptions"
    fail=1
fi

stats=$(awk '
/SOAK epoch=/ {
    n++
    line = $0
    sub(/^.*SOAK epoch=/, "", line)
    split(line, parts, /[ \t]+/)
    e = parts[1] + 0
    if (first == "") first = e
    if (n > 1 && e <= prev) bad++
    last = e
    prev = e
}
END { print n, first + 0, last + 0, bad + 0 }
' "$LOG.clean")
read -r heartbeats first last nonmono <<<"$stats"
heartbeats=${heartbeats:-0}
first=${first:-0}
last=${last:-0}
nonmono=${nonmono:-0}
if [ "$heartbeats" -lt "$MIN_HEARTBEATS" ] || [ "$last" -le "$first" ] || [ "$nonmono" -ne 0 ]; then
    echo "SOAK FAIL: insufficient/non-monotonic heartbeats ($heartbeats, $first..$last, nonmono=$nonmono)"
    fail=1
fi

elapsed=$((end - start))
min_epoch=$((elapsed * 2))
if [ "$last" -lt "$min_epoch" ]; then
    echo "SOAK FAIL: epoch progress $last < $min_epoch after ${elapsed}s"
    fail=1
fi

if ! log_mtime=$(stat -c %Y "$LOG" 2>/dev/null); then
    echo "SOAK FAIL: cannot stat log mtime"
    fail=1
else
    mtime_lag=$((end - log_mtime))
    if [ "$mtime_lag" -lt 0 ]; then
        mtime_lag=$((mtime_lag * -1))
    fi
    if [ "$mtime_lag" -gt 60 ]; then
        echo "SOAK FAIL: log stopped updating ${mtime_lag}s before QEMU end"
        fail=1
    fi
fi

if [ "$fail" -eq 0 ]; then
    echo "SOAK PASS: ${elapsed}s, $heartbeats heartbeats, epochs $first..$last, zero panics"
    exit 0
fi
echo "SOAK FAIL: ${elapsed}s, $heartbeats heartbeats, epochs $first..$last"
exit 1
