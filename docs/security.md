# Security

Self-audit date: 2026-12-29. This page records the threat model, the hardening
applied after the audit, and what is still open.

## Threat model

- **Trusted:** boot firmware/QEMU, kernel image and RAM, kernel-mode tasks
  (including the virtio-blk driver task under QEMU).
- **Untrusted:** CPL=3 user code (currently the T11 test task and any future
  user process). Device-supplied virtqueue data is only as trusted as QEMU.

## Hardening applied

1. **Correct user descriptors + STAR.** GDT `0x20` = user data, `0x28` = user
   code (DPL=3, L=1); `STAR[63:48] = 0x1B`. `sysretq` loads CS=0x2b (user
   code, 64-bit) and SS=0x23 (user data) at CPL=3.
2. **TSS + user-fault containment.** `src/gdt.rs` installs a 64-bit TSS at
   selector `0x30`; `user_test::run()` sets `TSS.RSP0` before entering CPL=3.
   `exc_dispatch` detects `frame.cs & 3 == 3`, prints `USER EXCEPTION` and
   kills the task instead of halting the kernel.
3. **W^X for user and kernel memory.** User code is copied to its frame and
   mapped RX (`PRESENT | USER`); stack/message pages are RW + NX. At boot
   `harden::lock_image` splits the kernel 2 MiB pages and applies section
   permissions: `.text` RX, `.rodata` R + NX, `.data`/`.got`/`.bss` RW + NX.
   Low memory below 1 MiB keeps boot permissions so the AP trampoline at
   `0x8000` stays executable.
4. **SMEP + SMAP.** `cpu::init()` enables CR4.SMEP/SMAP when CPUID advertises
   them; harnesses run QEMU with `-cpu qemu64,+smep,+smap`. Kernel accesses to
   user pages (`SYS_WRITE`, `SYS_IPC_RECV`) are bracketed by `stac`/`clac`.
5. **Isolated user PML4.** `PageManager::clone_pml4_for_user()` clones the
   PML4 plus the `PML4[0] → PDPT[0] → PD[0]` path; user mappings/splits never
   mutate the kernel's shared tables, and `user_test::run()` switches CR3 to
   the user PML4. Kernel mappings stay supervisor-only.
6. **Permission-aware syscall pointers + sanitization.** `SYS_WRITE` reads
   only code/stack/msg and rejects control characters except `\n`, `\r`, `\t`
   (rejects invalid writes with `SYSCALL_ERR`); `SYS_IPC_RECV` writes only to
   stack/msg. `SYS_EXIT` now terminates the calling task. `SYS_TEST_EXIT` is
   gated on `user_test::test_exit_armed()`.
7. **SMP + RAM bounds.** PerCpu slots use `size_of::<PerCpu>()` (128 B) stride;
   frame span is capped at `bitmap_bytes * 8` (16 GiB for the 512 KiB bitmap).
8. **ACPI validation.** RSDP (signature + standard/extended checksum), SDT
   table lengths (36..1 MiB), table checksums, and MADT entry bounds are
   validated before use.

## Remaining gaps

- The driver "isolated" PML4 (`clone_current_pml4`) still shares all lower
  page tables with the core; isolation is fault containment, not a memory
  boundary (driver code is trusted kernel mode).
- No general process model: one test user task, shared kernel mappings, no
  per-process CR3 management beyond the T11 user PML4.
- Low memory below 1 MiB remains RWX (AP trampoline requirement).
- PVH boot info has no checksum; only magic and region-count caps are checked.
