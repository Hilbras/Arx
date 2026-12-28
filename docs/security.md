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
   code (DPL=3, L=1); `STAR[63:48] = 0x1B`. `sysretq` now loads CS=0x2b (user
   code, 64-bit) and SS=0x23 (user data) — previously the swap made CS point
   at a data descriptor (QEMU forced CS64; real hardware would fault).
2. **TSS + user-fault containment.** `src/gdt.rs` installs a 64-bit TSS at
   selector `0x30`; `user_test::run()` sets `TSS.RSP0` before entering CPL=3.
   `exc_dispatch` detects `frame.cs & 3 == 3`, prints `USER EXCEPTION` and
   kills the task instead of halting the kernel (previously a user `#PF`
   triple-faulted/QEMU exited).
3. **W^X user pages.** The user code page is copied via the identity map and
   mapped `PRESENT | USER` (RX, no write); stack/message pages are RW + NX.
4. **Permission-aware syscall pointers.** `is_valid_user_read_range` allows
   code/stack/msg (`SYS_WRITE`); `is_valid_user_write_range` allows only
   stack/msg (`SYS_IPC_RECV`).
5. **Gated test backdoor.** `SYS_TEST_EXIT` succeeds only while
   `user_test::test_exit_armed()` (set just before `jump_to_user`).
6. **PerCpu slot stride.** Slots use `size_of::<PerCpu>()` (128 B) instead of
   64 B, fixing BSP/AP struct overlap at `0x6000 + n*64`.
7. **Frame bitmap cap.** `choose_span` caps frames at `bitmap_bytes * 8`
   (16 GiB for the 512 KiB bitmap), preventing a `.bss` overflow on larger RAM.

## Remaining gaps

- No SMEP/SMAP (`CR4` only sets PAE); the low 1 GiB kernel identity map is
  still RWX.
- The user task shares the kernel PML4; there is no per-process address space
  or supervisor/user memory isolation beyond leaf U/S bits.
- No general process model: `SYS_EXIT` is a stub and `SYS_WRITE` can inject
  serial control bytes (test/debug exposure only).
- ACPI/table and boot-info checksums are not verified (firmware/QEMU trusted).
- The driver "isolated" PML4 shares all lower page tables with the core.
