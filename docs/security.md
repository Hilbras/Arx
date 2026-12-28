# Security

Self-audit date: 2026-12-29. This page records the threat model, the hardening
applied after the audit, and what is still open.

## Threat model

- **Trusted:** boot firmware/QEMU, kernel image and RAM, kernel-mode tasks
  (including the virtio-blk driver task under QEMU).
- **Untrusted:** CPL=3 user code (the T11 test task, T15 test process, and any
  future user process). Device-supplied virtqueue data is only as trusted as
  QEMU.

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
   exit/wait/reap with per-process PML4, state and exit code; `SYS_EXIT(a1)`
   terminates the calling process. T15 verifies a CPL=3 process exiting 42.
6. **Driver private page tables.** T13 spawns the block driver with
   `clone_current_pml4_deep()` — every non-huge page-table level is a private
   copy, so driver page-table mutations cannot affect the core.
7. **Permission-aware syscalls + sanitization.** `SYS_WRITE` reads only
   code/stack/msg and rejects control chars except `\n`/`\r`/`\t`;
   `SYS_IPC_RECV` writes only stack/msg; `SYS_TEST_EXIT` is armed for T11 only.
8. **SMP + RAM bounds.** PerCpu slots use `size_of::<PerCpu>()` (128 B) stride;
   frame span is capped at `bitmap_bytes * 8` (16 GiB for the 512 KiB bitmap).
9. **ACPI validation.** RSDP signature + standard/extended checksum, SDT length
   (36..1 MiB) + checksum, and MADT entry bounds are validated.
10. **PVH validation.** `boot::parse` checks magic, version ≤ 1, identity-map
    bounds/alignment for boot info and memmap, entries ≤ 128, and overflow-safe
    region ranges (the PVH ABI has no checksum field).

## Remaining gaps

- Driver still runs in kernel mode with kernel mappings (private page tables,
  shared data frames); isolation is fault containment, not a privilege
  boundary. A true boundary needs a CPL=3/restricted driver service model.
- Process manager is minimal: kernel-side create/start/wait/reap, no
  `fork`/user-spawn syscall, single-CPU scheduling only. Reap frees user data
  frames and the process's private page-table frames.
- IPC rings remain kernel-global (not per-process capability handles).
