# Hilbras Arx

Experimental high-performance OS kernel written in Rust (`no_std`), targeting
x86_64 first with a RISC-V port planned later. Full documentation lives in
`docs/`; working plans, benchmarks, timing logs, and AI handoff notes live in
`.tmp/` (git-ignored).

## Design goals

1. **High performance** on real workloads — measured against Linux on identical hardware, not claimed.
2. **Crash isolation** for drivers/services without paying pure-microkernel IPC overhead.
3. **Modern I/O** — batched async submission/completion (the `io_uring` model) as a core primitive.

## Architecture: hybrid kernel

- Small privileged **core**: scheduler, physical/virtual memory manager, IPC mechanism, interrupt dispatch.
- Block driver runs as an **isolated address-space task** with its own PML4; core
  communicates through shared SPSC submission/completion rings.
- Components communicate via **low-latency shared-memory message passing** — one trap per *batch*, not per message.
- Block path uses shared guest frames with virtio DMA and completion rings.

The driver-fault test kills the driver task and leaves the core alive. Performance
is measured, not assumed; current numbers are QEMU TCG only, not native hardware
throughput.

## Performance levers (implemented vs planned)

1. **Scheduler** — implemented: per-CPU round-robin runqueues with affinity and
   idle stealing, preemptive BSP ticks, cooperative AP scheduling, 32 KiB task
   stacks. One global `SCHED` lock still spans the queues. Planned: AP timer,
   per-CPU locks, topology/NUMA placement.
2. **Memory manager** — implemented: 4 KiB frame bitmap, page tables, free-list
   heap, demand faults. Planned: slab/size-class allocator, huge pages.
3. **Syscall/IPC path** — implemented: syscall/sysret gate and SPSC shared rings.
   Planned: true batched wakeups, fewer traps per message.
4. **Locking & concurrency** — gap: scheduler and serial share global locks.
   Planned: per-CPU data, RCU-style read-mostly structures, no global hot locks.
5. **I/O stack** — implemented: legacy virtio-blk split virtqueue, shared guest
   frames, async submit/wait rings. Planned: interrupt coalescing, zero-copy
   user buffers.
6. **Cache locality** — PerCpu is 64-byte aligned. Planned: cache-line-padded
   ring indices, prefetch-friendly layouts, false-sharing avoidance beyond rings.

## Toolchain

| Layer | Choice |
|-------|--------|
| Language | Rust (`no_std`), stable where possible |
| Boot | PVH direct boot via QEMU `-kernel` (M1); Limine/UEFI planned when real hardware boot matters |
| Arch | x86_64 first; RISC-V port later |
| Emulator | QEMU (`qemu-system-x86_64`) |
| Serial console | 16550 UART for early output before display init |

## Milestones

Each milestone must **boot and be measurable** before the next begins. QEMU
self-tests gate every milestone; measured numbers are recorded in `.tmp/`.

- **M1 — Boot skeleton.** `no_std` kernel boots under QEMU, prints to serial. Done.
- **M2 — Memory.** Physical frame allocator, virtual paging, heap allocator. Done.
- **M3 — Scheduler.** IDT, exceptions, LAPIC timer, preemptive task switching. Done.
- **M4 — SMP.** MADT parse, AP bring-up, 2 CPUs online, per-CPU scheduler
  queues with `spawn_any`/stealing and AP idle tasks. Done. AP tasks are
  cooperative and one global `SCHED` lock remains; an AP timer and per-CPU
  locks remain future work.
- **M5 — IPC/syscalls.** syscall/sysret gate, user-mode test task, SPSC rings,
  measured IPC round-trip. Done.
- **M6 — Driver framework.** Isolated virtio-blk task, async block API,
  driver-fault containment. Done. No network driver yet.
- **M7 — Stability/performance.** Head-to-head QEMU TCG numbers vs Linux were
  recorded (local `.tmp/BENCHMARKS.md`). Benchmarks done; soak final
  verification pending at time of this update.

## Reference designs to crib (legally, by reimplementing in Rust idioms)

- **Linux** — scheduler (EEVDF), mm (SLUB, THP), io_uring.
- **seL4** — verified low-overhead IPC micro-architecture.
- **Redox / Theseus** — proven Rust kernel crate layouts.
- **Fuchsia/Zircon** — capability-based security + hybrid structure.
