# SMP

The BSP discovers CPUs through ACPI MADT, brings secondary CPUs online with
INIT-SIPI-SIPI, and each CPU runs its own scheduler loop: per-CPU runqueues
(protected by per-CPU locks, no global scheduler lock), an idle task on every
AP, per-CPU LAPIC timers (preemptive on both BSP and APs), and `CPU_ANY` tasks
that can run on or be stolen by any online CPU.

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

## Per-CPU structures (`src/smp.rs`)

```rust
#[repr(C, align(64))]
pub struct PerCpu {
    pub cpu_id: u32,
    pub ticks: u64,
    pub lapic: u64,
    pub kernel_rsp: u64,
    pub scratch_rsp: u64,
    pub current_task: u64,
    pub in_sched: u8,
}
```

- `init_bsp()` allocates a `PerCpu` and writes it to `IA32_GS_BASE`
  (`MSR 0xC0000101`); `this_cpu()` reads GS base again via `rdmsr`.
- Helpers: `cpu_id()`, `set_kernel_rsp()`, `set_current_task()/current_task()`,
  `set_in_sched()/in_sched()`.
- Per-CPU slots live in a fixed low-memory pool at `0x6000 + n*64`
  (`size_of::<PerCpu>()` stride, `0x6000..0x6f00`, up to 60 CPUs; low memory
  is RW+NX after `harden::lock_image`).
- `OFF_KERNEL_RSP` and `OFF_SCRATCH_RSP` are `offset_of!` constants used by
  the syscall stub. `kernel_rsp` and `PerCpu.current_task` are updated on
  every task switch (`sched::set_active_stack`); `TSS.RSP0` is updated for
  CPU 0 only. User context lives on the per-task kernel stack.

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
- Loads the kernel GDT (`smp::load_kernel_gdt()`), the shared IDT
  (`idt::load()`), and enables SMEP/SMAP (`cpu::init()`).
- Enables this CPU's local APIC (`Lapic::enable` / SIVR) and arms its own
  LAPIC timer with the BSP-calibrated 50 Hz interval. Vector 32's gate and
  `LAPIC_FOR_IRQ` are installed, and the LAPIC timer calibrated once, before
  AP bring-up in `main.rs`.
- Calls `sched::ap_start()`: creates the CPU-affine `ap_idle` task and switches
  into it. The idle loop spins briefly and calls `sched_yield()`, picking up
  `spawn_any` tasks assigned to or stolen onto this CPU.

Both BSP and APs are preemptible via their local LAPIC timer (vector 32). The
earlier AP-timer wedge was avoided by registering the timer gate and
calibration before bring-up and enabling each AP's own SIVR; T18 verifies
preemption on CPU 1.

## Per-CPU scheduler summary

- `CpuSched` (`CPUS[cpu]` mutex) holds each CPU's queue, `current` task and
  `pending_prev` handoff slot; `MAX_CPUS = 32`.
- `spawn_any`/`spawn_with_arg_any` place tasks on the least-loaded online CPU;
  `spawn_with_affinity` pins to a chosen CPU; default spawns stay CPU 0 pinned.
- Idle CPUs steal `Ready` `CPU_ANY` or CPU-affine tasks by locking one victim
  queue at a time (no nested CPU locks).
- `PerCpu.in_sched` and `PerCpu.current_task` make scheduler flags per-CPU.
- A leaving task stays in `pending_prev` until the newly resumed task calls
  `finish_handoff()`, so a remote CPU can never steal a task before
  `switch_to` saves its `rsp`.
- `CPUS_ONLINE` is an `AtomicU32` used by T9/T17/T18.
- `BSP_PML4` stores the BSP's PML4 physical address as `u32` (frames fit
  below 4 GiB in QEMU configurations).

## Verified by tests

- **T9** — AP bring-up (`CPUS_ONLINE >= 2`).
- **T17** — four `spawn_any` workers record their `cpu_id`; both CPU 0 and
  CPU 1 must make progress (`cpu_mask == 0x3`), then all four must report
  `DONE` after `STOP` (`done == 4`), exercising Finished-task handoff.
- **T18** — two non-yielding CPU1-pinned spinners both advance and CPU1's
  per-CPU timer tick counter increases, proving AP timer preemption.

## Next steps

1. Reduce cross-CPU stealing traffic and add load metrics; RCU-style
   read-mostly structures where needed.
2. Add CPU hotplug/topology awareness (NUMA placement).
