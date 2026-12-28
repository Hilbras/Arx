# SMP

SMP support is deliberately minimal: the BSP brings secondary CPUs online, they
increment an online counter, and halt. All scheduling remains on the BSP.

## ACPI discovery (`src/acpi.rs`)

- The PVH boot info supplies the RSDP physical address.
- `find_madt(rsdp_paddr)` validates the `"RSD PTR "` signature and checksum
  (extended checksum for ACPI 2.0+), prefers the XSDT (revision ≥ 2), falls
  back to the RSDT, and scans for an `"APIC"` (MADT) table. Every candidate
  table's length (36..1 MiB) and checksum are validated; MADT entries are
  bounded by the table length.
- `parse_madt` reads the local APIC base and walks variable-length entries:
  - type 0 (`MADT_LAPIC`, ≥ 8 bytes): `acpi_uid`, `apic_id`, flags
    (`ENABLED` bit 0 or `ONLINE_CAPABLE` bit 1 → enabled);
  - type 1 (`MADT_IOAPIC`, ≥ 12 bytes): records `ioapic_base`.
- Yields `MadtInfo { cpus: [CpuEntry; 32], nr_cpus, lapic_base, ioapic_base }`.
- Checksums are not verified; signature matching is used instead.

## Per-CPU structures (`src/smp.rs`)

```rust
#[repr(C, align(64))]
pub struct PerCpu {
    pub cpu_id: u32,
    pub ticks: u64,
    pub lapic: u64,
    pub kernel_rsp: u64,
    pub user_rsp: u64,
    pub user_rip: u64,
    pub user_rflags: u64,
    pub user_r8: u64,
    pub user_r9: u64,
    pub user_r10: u64,
    pub user_r11: u64,
}
```

- `init_bsp()` allocates a `PerCpu` and writes it to `IA32_GS_BASE`
  (`MSR 0xC0000101`); `this_cpu()` reads GS base again via `rdmsr`.
- Per-CPU slots live in a fixed low-memory pool at `0x6000 + n*128`
  (`size_of::<PerCpu>()` stride, `0x6000..0x6f00`, up to 30 CPUs; low memory
  is RW+NX after `harden::lock_image`).
- `OFF_KERNEL_RSP`, `OFF_USER_RSP`, `OFF_USER_RIP`, `OFF_USER_RFLAGS`,
  `OFF_USER_R8..R11` are `offset_of!` constants used by the syscall stub's
  `gs:[...]` accesses.

## AP bring-up

`bring_up(apic_id, lapic, pml4_paddr, _)`:

1. Copies the embedded `ap_trampoline.bin` to physical `0x8000` (SIPI vector
   8; page is RW+NX in the hardened map), then `harden::set_page_rx(0x8000)`
   makes it RX for the AP. The blob is linked at 0x8000 by `build.rs`.
2. Fills a control block at physical `0x5000`:
   - `+0x00` magic `0x4F47_5041` ("APGO")
   - `+0x08` stack top (from heap, 16 KiB)
   - `+0x10` `ap_main` pointer
   - `+0x18` per-CPU pointer (also loaded into GS_BASE by the AP)
   - `+0x20` PML4 physical address
   - `+0x28` done flag
3. Sends INIT → waits 10 ms → SIPI(8) → waits 200 µs → second SIPI if the
   done flag is still 0.
4. Returns whether the done flag was set.

### AP trampoline (`kernel/ap_trampoline.s`)

- Runs at `0x8000` in 16-bit real mode: resets segments, installs a tiny IVT
  pointing at a `hlt; jmp` handler, writes diagnostic bytes to COM1, checks
  the "APGO" magic (parks otherwise).
- Loads a flat GDT (32-bit code at `0x08`, data at `0x10`, then 64-bit code at
  `0x18`), sets `CR0.PE`, far-jumps to 32-bit protected mode.
- Enables PAE, loads `CR3` from the control block's PML4, sets `EFER.LME|NXE`,
  enables paging, far-jumps to the 64-bit `L=1` segment.
- Loads segments, sets `GS_BASE` from the block, sets `RSP` to the block's
  stack, writes `1` to the done flag, and calls the entry (`ap_main`).

The trampoline uses a 4-descriptor GDT so the first jump targets a 32-bit
segment and the second (after `EFER.LME`+paging) targets the 64-bit one.

### `ap_main`

- Increments `CPUS_ONLINE` (initial value 1 for the BSP).
- Halts forever in a `hlt` loop. It does not install an IDT, does not arm its
  timer, and does not touch the scheduler.

Project notes record that the AP timer was removed because QEMU TCG runs the
AP LAPIC timer ~1000× too fast and wedges the BSP; also, `lidt` on the AP
interfered with the BSP's T8 test.

## Current limits

- One global runqueue (`SCHED`); per-CPU runqueues are not implemented.
- APs do not execute tasks or participate in load balancing.
- `CPUS_ONLINE` is an `AtomicU32` used by T9.
- `BSP_PML4` stores the BSP's PML4 physical address as `u32` (frames fit
  below 4 GiB in QEMU configurations).

## Next steps

1. Give the AP an IDT and its own timer (carefully, given TCG timing).
2. Add per-CPU runqueues hanging off `PerCpu` with a shared task list and
   atomic stealing.
3. Extend T9 to assert both CPUs make concurrent scheduling progress.
