# Roadmap

This is the public status summary; the detailed working plan and benchmark
records are kept locally in `.tmp/` (git-ignored).

## Completed milestones

| Milestone | Outcome | Verified by |
|---|---|---|
| M1 — Boot skeleton | PVH boot under QEMU, serial output | `Hilbras Arx kernel` banner in `.tmp/test-serial.log` |
| M2 — Memory | frame bitmap, page tables, 16 MiB heap | T1–T5 |
| M3 — Scheduler | IDT exceptions, LAPIC timer, preemptive switching | T6–T8 |
| M4 — SMP | MADT parse, AP bring-up, per-CPU queues and LAPIC timers | T9, T17, T18 |
| M5 — IPC/syscalls | `syscall`/`sysret`, CPL=3 task, SPSC rings | T10, T11 |
| M6 — Driver framework | isolated virtio-blk task, async block API, fault containment | T12–T14 |

A normal harness run prints `TEST RESULT: PASS` and exits QEMU with code 67.

## M7 — Stability & Performance (in progress)

Done:

- Benchmark suite (`--features bench`) and Linux comparison numbers recorded
  in `.tmp/BENCHMARKS.md` (QEMU TCG only, local).
- Soak mode (`--features soak`) and `run-soak.sh` harness with leak and
  heartbeat checks; a 120 s smoke run passed (`SOAK PASS: 120s, 33
  heartbeats, epochs 64..2112, zero panics`).
- Per-CPU scheduler: per-CPU `Mutex<CpuSched>` queues/current, `affinity`/
  `CPU_ANY`, least-loaded placement, idle stealing, AP `ap_start()` with affine
  idle task; default spawns stay CPU 0 pinned (T17 verifies both CPUs run
  `spawn_any` workers and all finish).
- Concurrency correctness: per-CPU scheduler locks (no global `SCHED` lock)
  and a switch handoff (`pending_prev` + `finish_handoff`) so a yielding task
  is never stealable before `switch_to` saves its `rsp`. `Process` is boxed
  in the process map, removing a BTreeMap stack overflow on the `SYS_SPAWN`
  path. Serial output uses an atomic line lock.
- AP timer preemption: LAPIC timer gate + calibration are installed before AP
  bring-up; each AP enables its LAPIC SIVR and arms its own 50 Hz timer. T18
  proves two non-yielding CPU1 spinners are preempted. Soak timer-stall check
  now reads the BSP's per-CPU tick counter.
- Memory footprint: full harness passes at 20 MiB guest RAM (18 MiB fails
  reserving the 16 MiB heap); test/soak harnesses use `-m 64M`.

Pending evidence:

- The recorded `.tmp/soak-24h.log` ends at a mid-run heartbeat (`SOAK epoch=1368000`)
  without a `SOAK PASS` line; `.tmp/soak-24h.result.log` is 0 bytes. Re-run
  `./run-soak.sh` to completion before marking M7 done.

## Planned next steps

1. **Soak completion** — run the full 24h soak and record the result.
2. **Remaining contention** — move the kernel heap off its single global lock
   (slab/per-CPU caches), reduce cross-CPU stealing overhead, RCU-style
   read-mostly structures where needed.
3. **Memory** — slab/size-class allocator instead of first-fit free-list;
   huge pages; PCID to reduce TLB flushes.
4. **IPC** — true batched wakeups (one trap per batch). Ring indices are now
   cache-line padded (`PaddedHead`/`PaddedTail`); the whole-operation lock
   remains until batching lands.
5. **I/O** — interrupt coalescing, zero-copy user buffers, modern virtio, more
   drivers (network).
6. **Hardware boot** — Limine/UEFI image for bare metal.
7. **RISC-V port** — planned after x86_64.

## Security

- 2026-12-29 self-audit hardened GDT/TSS (CPL=3 fault containment), full W^X
  (user, kernel image, low 1 MiB; AP trampoline page RX), SMEP/SMAP, isolated
  user PML4 + process manager (`SYS_SPAWN`/`SYS_WAIT`/`SYS_EXIT`, per-process
  IPC rings), deep driver page tables, read/write syscall pointer checks,
  gated `SYS_TEST_EXIT`, ACPI/PVH validation; see [Security](security.md).

## Known gaps / limits (honest list)

- Scheduler uses per-CPU preemptive LAPIC timers and per-CPU locks, but
  process tasks are pinned to CPU 0; the kernel heap still uses a global lock.
- Minimal process manager (create/start/wait/reap, `SYS_SPAWN`/`SYS_WAIT`/
  `SYS_EXIT`, per-process IPC rings, reaps data + private page-table frames);
  driver runs as kernel mode with private page tables (fault containment, not
  privilege boundary); no fork/exec.
- User mode is test processes (T11/T15/T16) with per-process PML4; no general
  userspace API beyond the listed syscalls.
- Heap is first-fit with boundary tags; fragmentation under long churn is a
  known risk.
- No network driver; block driver is legacy PCI I/O polling.
- `bench` figures are QEMU TCG and not comparable as native hardware numbers.

## Risk register

- QEMU-PVH quirks: keep the boot harness and test every risky change.
- AP bring-up timing (INIT-SIPI delays) is load-bearing.
- Heap fragmentation under churn; revisit with a size-class allocator.
- Lock contention once per-CPU work lands.
