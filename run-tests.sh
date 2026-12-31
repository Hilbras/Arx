#!/usr/bin/env bash
# Hilbras Arx kernel boot-test harness.
# Builds the kernel, boots it in QEMU with the isa-debug-exit device, and
# asserts the exit code: 67 = TEST PASS (byte 0x21 through the exit device),
# anything else = fail. Serial log is kept for debugging at .tmp/test-serial.log.
set -u
cd "$(dirname "$0")"

cargo build --target x86_64-unknown-none || exit 1
KERNEL=target/x86_64-unknown-none/debug/arx-kernel
mkdir -p .tmp
DISK="${ARX_TEST_DISK:-/tmp/arx-blk.img}"
truncate -s 1M "$DISK"

rm -f .tmp/test-serial.log
# `-serial file:` buffers output and can report a stale log on early exit.
# Unbuffered stdout gives a trustworthy serial log and preserves QEMU's code.
timeout 60 stdbuf -o0 -e0 qemu-system-x86_64 \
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
    >.tmp/test-serial.log 2>&1
CODE=$?

if [ "$CODE" -eq 67 ]; then
    echo "BOOT-TEST: PASS (exit $CODE)"
    tail -1 .tmp/test-serial.log
    exit 0
else
    echo "BOOT-TEST: FAIL (exit $CODE)"
    tail -20 .tmp/test-serial.log
    exit 1
fi
