# Hilbras Arx

An experimental high-performance OS kernel written in Rust (`no_std`), targeting
x86_64 first with a RISC-V port planned later. See [`docs/`](docs/README.md) for
the full documentation, including the [roadmap](docs/roadmap.md) and
[reference](docs/reference.md). Working plans, benchmark logs, and soak timing
artifacts live in `.tmp/` (git-ignored, local only).

**Full documentation:** [`docs/`](docs/README.md) — architecture, boot, memory,
interrupts, scheduling, SMP, syscalls, IPC, drivers, testing, building,
reference, and roadmap.

## Design goals

1. **High performance** on real workloads — measured against Linux on identical
   hardware, not claimed.
2. **Crash isolation** for drivers/services without paying pure-microkernel IPC
   overhead.
3. **Modern I/O** — batched async submission/completion (the `io_uring` model)
   as a core primitive.

## Architecture: hybrid kernel

- Small privileged **core**: scheduler, physical/virtual memory manager, IPC
  mechanism, interrupt dispatch.
- Block driver runs as an **isolated address-space task** with its own PML4;
  core communicates through shared SPSC submission/completion rings.
- Components communicate via **low-latency shared-memory message passing** — one
  trap per *batch*, not per message.
- Block path uses shared guest frames with virtio DMA and completion rings.

The driver-fault test kills the driver task and leaves the core alive.

## Status

| Milestone | Outcome |
|-----------|---------|
| M1 — Boot skeleton | Done: PVH boot under QEMU, serial output. |
| M2 — Memory | Done: frame bitmap allocator, page tables, kernel heap. |
| M3 — Scheduler | Done: IDT, exceptions, LAPIC timer, preemptive switching. |
| M4 — SMP | Done: MADT parse, AP bring-up, per-CPU locked runqueues, AP idle tasks, T17 verifies both CPUs run and finish tasks. |
| M5 — IPC/syscalls | Done: syscall/sysret gate, user-mode test task, SPSC rings. |
| M6 — Driver framework | Done: isolated virtio-blk task, async block API, fault containment. |
| M7 — Stability/perf | Benchmarks vs Linux recorded (QEMU TCG); 24h soak final verification pending. |

## Building and testing

Requires a Rust nightly/stable toolchain with the `x86_64-unknown-none` target,
`gcc`/`cc`, and `qemu-system-x86_64` on `PATH` (a vendored copy lives in
`.tools/bin/`):

```sh
rustup target add x86_64-unknown-none
PATH="$PWD/.tools/bin:$PATH" ./run-tests.sh   # builds, boots in QEMU, asserts exit 67
```

The 24-hour soak can be run with `./run-soak.sh`; it logs to `.tmp/soak.log`.

## Layout

- `src/` — kernel core: scheduler, paging, heap, IPC, syscalls, SMP, virtio-blk,
  self-tests and benchmarks.
- `kernel/` — PVH boot stub, AP trampoline, task-switch assembly, linker script.
- `build.rs` — assembles the stubs and wires them into the link.
- `PROJECT.md` — design goals and milestones; `docs/` — full documentation.
- `.tmp/` — local-only plans, benchmarks, soak/test logs, and AI handoff memory
  (git-ignored).

## License

No license file yet.
