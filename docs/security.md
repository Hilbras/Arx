# Security

Self-audit date: 2026-12-29. This page records the threat model, the hardening
applied after the audit, and what is still open.

## Threat model

- **Trusted:** boot firmware/QEMU, kernel image and RAM, kernel-mode tasks
  (including the virtio-blk driver task under QEMU).
- **Untrusted:** CPL=3 user code (the T11 test task, T15/T16 test processes,
  and any future user process). Device-supplied virtqueue data is only as
  trusted as QEMU.

## Hardening applied

1. **Correct user descriptors + STAR.** GDT `0x20` = user data, `0x28` = user
   code (DPL=3, L=1); `STAR[63:48] = 0x1B`. `sysretq` loads CS=0x2b (user
   code, 64-bit) and SS=0x23 (user data) at CPL=3.
2. **TSS + user-fault containment.** `src/gdt.rs` installs a 64-bit TSS at
   selector `0x30`; `TSS.RSP0` is set before entering CPL=3. `exc_dispatch`
   detects `frame.cs & 3 == 3`, prints `USER EXCEPTION` and kills the task
   instead of halting the kernel.
3. **W^X everywhere.** User code RX, stack/msg RW+NX. Boot `harden::lock_image`
   splits kernel 2 MiB pages: `.text` RX, `.rodata` R+NX, `.data/.got/.bss`
   RW+NX, low 1 MiB RW+NX. The AP trampoline page (`0x8000`) is RW only while
   copied, then switched RX (`harden::set_page_rx`) before SIPI.
4. **SMEP + SMAP.** `cpu::init()` enables CR4.SMEP/SMAP when CPUID advertises
   them; harnesses run QEMU with `-cpu qemu64,+smep,+smap`. User-page accesses
   in `SYS_WRITE`/`SYS_IPC_RECV` are bracketed by `stac`/`clac`.
5. **Isolated user PML4 + process manager.** `clone_pml4_for_user()` clones
   PML4 + `PML4[0]→PDPT[0]→PD[0]`; `src/process.rs` provides create/start/
   exit/wait/reap with per-process PML4, state, exit code and IPC rings;
   `SYS_SPAWN` copies a child blob from the caller's readable page,
   `SYS_WAIT` blocks for its exit code, `SYS_EXIT(a1)` exits the caller.
   T15/T16 verify process lifecycle and nested spawn/wait. Syscall frames are
   built on the per-task kernel stack (32 KiB), so yielding in a syscall
   cannot clobber another task's user context. `Process` values are boxed in
   `PROCS`, so BTreeMap insertion does not overflow the kernel stack.
6. **Driver private page tables.** T13 spawns the block driver with
   `clone_current_pml4_deep()` — every non-huge page-table level is a private
   copy, so driver page-table mutations cannot affect the core.
7. **Permission-aware syscalls + sanitization.** `SYS_WRITE` reads only
   code/stack/msg and rejects control chars except `\n`/`\r`/`\t`;
   `SYS_IPC_RECV` writes only stack/msg; `SYS_TEST_EXIT` is armed for T11 only.
8. **SMP + RAM bounds.** PerCpu slots use `size_of::<PerCpu>()` (64 B) stride;
   frame span is capped at `bitmap_bytes * 8` (16 GiB for the 512 KiB bitmap).
9. **ACPI validation.** RSDP signature + standard/extended checksum, SDT length
   (36..1 MiB) + checksum, and MADT entry bounds are validated.
10. **PVH validation.** `boot::parse` checks magic, version ≤ 1, identity-map
    bounds/alignment for boot info and memmap, entries ≤ 128, and overflow-safe
    region ranges (the PVH ABI has no checksum field).
11. **Per-CPU scheduler locks + switch handoff.** Each CPU's queue/current is
    protected by its own mutex (no global scheduler lock). A task that yields
    stays in `pending_prev` until the newly resumed task calls
    `finish_handoff()`, so another CPU cannot steal it before `switch_to`
    saves its `rsp`; `kill_task` only removes queued `Ready` tasks, never a
    task currently running on another CPU.
12. **AP timer + serial line lock.** Each AP enables its own LAPIC SIVR and
    arms a calibrated LAPIC timer; the timer gate/calibration exist before AP
    bring-up. `serial::print` takes an atomic line lock so concurrent CPUs do
    not interleave output; the panic handler force-unlocks it before printing.

## Remaining gaps

- Driver still runs in kernel mode with kernel mappings (private page tables,
  shared data frames); isolation is fault containment, not a privilege
  boundary. A true boundary needs a CPL=3/restricted driver service model.
- Process manager is minimal: `SYS_SPAWN` copies a code blob, no full
  fork/exec memory copy; process tasks are pinned to CPU 0. Reap frees user
  data frames and the process's private page-table frames.
- Scheduler queues use per-CPU locks and both BSP/AP timer preemption; process
  tasks are still pinned to CPU 0, and the kernel heap still uses a global lock.
- IPC rings are per-process fixed 64-entry arrays (not capability handles);
  there is no cross-process send syscall.
