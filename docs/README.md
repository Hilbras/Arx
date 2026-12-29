# Hilbras Arx — Documentation

Hilbras Arx is an experimental `no_std` Rust hybrid OS kernel for x86_64.
This directory documents how it is put together, how to build and test it, and
what is implemented versus planned.

## Contents

| Document | What it covers |
|---|---|
| [Architecture](architecture.md) | Big picture, boot sequence, address space layout |
| [Modules](modules.md) | Source and kernel assembly module map |
| [Boot](boot.md) | PVH entry stub, linker layout, `build.rs`, early bring-up |
| [Memory](memory.md) | Frame allocator, page tables, kernel heap |
| [Interrupts & Timer](interrupts.md) | IDT, exception handlers, LAPIC, PIT calibration |
| [Scheduling](scheduling.md) | Tasks, context switch, round-robin scheduler |
| [Preemption](preemption.md) | Timer-driven preemption path |
| [SMP](smp.md) | ACPI MADT, AP trampoline, per-CPU structures, current limits |
| [Syscalls & User Mode](user-mode.md) | `syscall`/`sysret` ABI, dispatcher, CPL=3 test task |
| [IPC](ipc.md) | Shared-memory SPSC rings and the IPC benchmark |
| [Drivers](drivers.md) | Legacy virtio-blk driver, isolated driver task, async block API |
| [Testing](testing.md) | Self-tests T1–T17, QEMU harness, soak and bench modes |
| [Building](building.md) | Toolchain, build/run commands, features, troubleshooting |
| [Reference](reference.md) | Constants: addresses, ports, MSRs, syscall numbers, tests |
| [Roadmap](roadmap.md) | Milestone status and next steps |
| [Security](security.md) | Threat model, hardening, remaining gaps |

## Related documents in the repository root

- [`PROJECT.md`](../PROJECT.md) — design goals and high-level architecture.
- [`README.md`](../README.md) — project landing page and quick start.

Local-only working files live in `.tmp/` (git-ignored, never uploaded): the
working plan, benchmark logs, soak/test timing logs, and the AI handoff memory
(`.tmp/PROJECT_MEMORY.md`).

## Project rules

1. Keep files small and readable — split rather than grow a large file.
2. Plans and timing/benchmark artifacts go in `.tmp/` and stay out of git.
3. `.tmp/PROJECT_MEMORY.md` is the AI's persistent project memory; update it
   every session.
4. Rewrite old code cleanly instead of porting it; optimize for speed and
   quality.
5. Every edit updates all docs and is pushed to GitHub.

## Status at a glance

- Milestones M1–M6 are implemented and covered by QEMU self-tests
  (`TEST RESULT: PASS`, QEMU exit 67).
- M7 has benchmark results and soak tooling; a 120 s soak smoke run passed,
  but the recorded 24-hour soak log does not contain a final completion marker,
  so M7 should be treated as pending final verification.
- Per-CPU scheduler queues use per-CPU locks (no global scheduler lock) with a
  switch handoff protocol; APs run `spawn_any` tasks cooperatively alongside a
  per-CPU idle task, and APs have no timer yet. See [SMP](smp.md) and
  [Roadmap](roadmap.md).
