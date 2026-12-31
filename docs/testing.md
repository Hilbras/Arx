# Testing

Boot tests run in QEMU with `isa-debug-exit` at port `0xF4`. Test code calls
`test::ok()` (writes 33 → QEMU exit code 67) or `test::fail(msg)` (writes 66 →
QEMU exit code 133). `run-tests.sh` asserts exit code 67.

## Self-tests

| Test | Module | What it proves |
|---|---|---|
| T1 | `main.rs` | frame alloc/free round-trip returns the freed frame |
| T2 | `main.rs` | map/unmap/translate at `0x8000_0000`, write-through, TLB reload |
| T3 | `main.rs` | heap `Box`, `Vec` growth, `String`/`format!` |
| T4 | `main.rs` | 2000-round xorshift heap stress churn |
| T5 | `main.rs` | heap usage after drops stays below 1 MiB |
| T6 | `main.rs`, `idt.rs` | intentional `#DE` is caught by the IDT and resumes |
| T7 | `main.rs` (resume path) | round-robin scheduler: 3 tasks × 100 yields |
| T8 | `preempt_test.rs` | timer preemption: two non-yielding spinners both advance |
| T9 | `preempt_test.rs` | `CPUS_ONLINE >= 2` after AP bring-up (APs arm LAPIC timers) |
| T10 | `ipc.rs` | 20,000 SPSC ring round-trips, payload integrity, timing < 100 µs |
| T11 | `user_test.rs`, `syscall.rs` | CPL=3 in cloned user PML4, RX code page, does `SYS_WRITE`, checks register preservation, exits via armed `SYS_TEST_EXIT` |
| T12 | `virtio_blk.rs` | PCI probe, device init, synchronous write/read checksum round-trip |
| T13 | `virtio_blk.rs` | isolated driver task + async `submit`/`wait` completion ring |
| T14 | `virtio_blk.rs`, `idt.rs` | injected `#PF` in driver task is contained; core survives |
| T15 | `process.rs`, `process_test.rs` | user process created in own PML4 runs, exits via `SYS_EXIT(42)`, wait/reap returns 42 |
| T16 | `process.rs`, `process_test.rs` | user process `SYS_SPAWN`s a child blob, `SYS_WAIT` returns 7, parent exits 7 (boxed `Process` keeps BTreeMap inserts off the 32 KiB stack) |
| T17 | `percpu_test.rs`, `sched.rs` | four `spawn_any` workers run on both CPU 0 and CPU 1 (`cpu_mask == 0x3`), and all four finish after `STOP` (`done == 4`) |
| T18 | `aptimer_test.rs`, `sched.rs` | two non-yielding CPU1-pinned spinners both advance under AP LAPIC timer preemption and exit after `STOP` |

A normal boot runs T1–T6 in `run_self_tests`, then continues from the T6
exception handler into T7–T9, T12–T14, T10, T15, T16, T17, T18, and T11. T11
exits QEMU.

## Harness (`run-tests.sh`)

```sh
cargo build --target x86_64-unknown-none
KERNEL=target/x86_64-unknown-none/debug/arx-kernel
timeout 60 stdbuf -o0 -e0 qemu-system-x86_64 \
    -kernel "$KERNEL" -m 64M -smp 2 -cpu qemu64,+smep,+smap \
    -display none -serial stdio \
    -no-reboot -net none \
    -device isa-debug-exit,iobase=0xf4,iosize=0x02 \
    -drive file=/tmp/arx-blk.img,format=raw,id=hd0,if=none \
    -device virtio-blk-pci,disable-modern=on,queue-size=128,drive=hd0 \
    > .tmp/test-serial.log 2>&1
```

- `truncate -s 1M /tmp/arx-blk.img` creates the disk image. Set
  `ARX_TEST_DISK` (tests) or `ARX_SOAK_DISK` (soak) to use a different image —
  useful when a long soak already holds the default image (QEMU takes a write
  lock on the drive, so a second QEMU on the same image fails to start).
- `-cpu qemu64,+smep,+smap` makes QEMU expose SMEP/SMAP so the kernel enables
  and tests them.
- Serial log is written unbuffered to `.tmp/test-serial.log`.
- Success criterion: QEMU exit code 67.
- Memory footprint: the full suite passes with `-m 20M`; `-m 18M` fails with
  `OOM reserving heap frames` (the kernel reserves a 16 MiB heap). The harness
  uses 64 MiB for comfortable headroom.

If `qemu-system-x86_64` is not on `PATH`, prepend the vendored toolchain:
`PATH="$PWD/.tools/bin:$PATH" ./run-tests.sh`.

## Feature modes

### `bench` (`src/bench.rs`)

Adds measurements and prints `BENCH arx ...` lines:

- `SYSCALL_ITERS = 2000` no-op syscalls from user mode (`SYS_BENCH` → 0),
  timed from `mark_syscall_start()` to `report_syscall()` at T11 exit.
- Context switches: two tasks × 5000 `sched_yield` calls, prints
  `ctxsw_per_s`.
- Demand page faults: 4096 pages over `0x9000_0000`; `handle_page_fault()`
  allocates and maps a frame on `#PF`, then measures ns/fault and faults/s.
- Virtio-blk throughput: 1024×512 B writes and reads, prints KiB/s.

### `soak` (`src/soak.rs`)

`run-soak.sh` builds `--features soak` and runs QEMU until `timeout` sends
TERM (`SOAK_SECONDS`, default 86400). The loop:

- `churn_frames`: allocate/map/write/verify/unmap/free 32 pages per round.
- `churn_ipc`: 64 ring send/recv pairs.
- `churn_tasks`: spawn 4 workers, yield, randomly kill 1–2, verify progress,
  then kill/reap all four.
- Every 64 rounds prints `SOAK epoch=... frames=used/total heap=used
  allocs=... frees=... worker_ticks=... timer_ticks=...` and asserts:
  - `frames_used == baseline` (no frame leak),
  - `heap_used < 1 MiB`,
  - `timer_ticks` increased (timer not stalled).

`run-soak.sh` checks:

- QEMU exit code 124 (timeout hit);
- no `KERNEL PANIC`, `TEST RESULT: FAIL`, soak failure markers;
- no unexpected `=== CPU EXCEPTION` lines (vector 0 T6 is allowed);
- at least `SOAK_MIN_HEARTBEATS` (default 10) monotonic epochs;
- epoch progress ≥ `2 × elapsed seconds`;
- log file still being updated within 60 s of QEMU end.

Short soak smoke runs (60 s and 120 s) pass; a full 24h run has not yet been
recorded to completion; see [Roadmap](roadmap.md).

## Exit codes

| Byte written to 0xF4 | QEMU exit code | Meaning |
|---:|---:|---|
| 33 | 67 | `TEST RESULT: PASS` |
| 66 | 133 | `TEST RESULT: FAIL` |
