# Architecture

Hilbras Arx is a hybrid kernel: a small privileged core and isolated
driver tasks that live in their own top-level address spaces and talk to the
core over shared-memory rings.

## High-level structure

```
          +---------------------------------------------------+
          |                  user task (CPL=3)                |
          |  syscall -> kernel -> sysret                      |
          +----------------------+----------------------------+
                                 |
          +----------------------v----------------------------+
          |        kernel core (CPL=0, per-CPU scheduler)     |
          |                                                   |
          |  sched      per-CPU round-robin queues + stealing |
          |  paging     PML4, 4 KiB mappings, TLB invalidate  |
          |  frame      bitmap physical frame allocator       |
          |  heap       first-fit free-list GlobalAlloc       |
          |  idt        vectors 0-31 exceptions, 32 timer     |
          |  lapic      LAPIC timer + PIT calibration         |
          |  ipc        two SPSC rings (kernel <-> user)      |
          |  virtio_blk block API + driver task host          |
          +-------------+---------------------+---------------+
                        | SPSC submit/cmp     | SPSC rings
                        v                     v
          +---------------------+   +-----------------------+
          | block driver task   |   | future isolated       |
          | own PML4, virtio-blk|   | services             |
          +---------------------+   +-----------------------+
```

See [Modules](modules.md) for the source/module map.

## Boot sequence

`kernel_main(hvm_start_info_paddr)` in `src/main.rs` performs, in order:

1. Initialise COM1, install the kernel GDT + TSS (`gdt::init`), enable
   SMEP/SMAP when supported (`cpu::init`), print the banner.
2. Parse the PVH boot info (`boot::parse`), print usable RAM regions.
3. Choose the frame span above `__bss_end`, initialise the bitmap allocator.
4. Reserve and zero the 16 MiB heap backing frames.
5. Allocate a new PML4, copy the boot identity map entry, switch CR3, then
   lock down kernel image permissions (`harden::lock_image`: W^X).
6. Initialise per-CPU state (BSP), allocate the per-CPU slot, install
   `syscall` MSRs.
7. Map the heap at 4 GiB, initialise `KERNEL_HEAP`.
8. Parse ACPI (RSDP from PVH) to find the MADT and LAPIC base.
9. Mask the PIC, install the IDT.
10. Map the BSP LAPIC, register timer vector 32, set `LAPIC_FOR_IRQ` and
    calibrate LAPIC ticks once, then bring up APs listed as enabled in the
    MADT (each AP enables its own LAPIC and arms its timer).
11. Run self-tests T1–T18; on success continue into T7–T9 scheduling tests,
    virtio-blk tests, IPC benchmark, T15/T16 process lifecycle tests, T17
    per-CPU scheduling, T18 AP timer preemption, and finally the CPL=3 T11
    user task which exits QEMU with `TEST RESULT: PASS` (exit 67).

With `--features bench` the flow additionally runs benchmarks before exiting.
With `--features soak` it enters the soak loop instead of the user task.

## Address space layout

| Region | Virtual/physical | Notes |
|---|---|---|
| Kernel load | physical `0x100000` | linker script `. = 1M` |
| Boot identity map | virtual 0..1 GiB = physical 0..1 GiB | split by harden: W^X per section, low 1 MiB RW+NX, trampoline page RX |
| Kernel image | identity mapped | `.text` RX, `.rodata` R+NX, `.data/.got/.bss` RW+NX; end at `__bss_end` |
| Frame bitmap | in `.bss` | `static mut BITMAP: [u64; 65536]` = 512 KiB, covers 16 GiB of frames (capped) |
| Frame span | e.g. `0x25f000..` | largest usable region above `__bss_end` |
| Kernel heap | virtual `0x1_0000_0000` (4 GiB), 16 MiB | backed by reserved physical frames |
| LAPIC window | virtual `0x1_0100_0000` | maps 2 pages of LAPIC MMIO, `NO_CACHE | NO_EXEC` |
| User process pages | `0x400000` code (RX), `0x401000` stack (RW), `0x403000` msg (RW) | mapped in a cloned user PML4 per process (T11/T15/T16), kernel mappings supervisor-only |
| Soak scratch | `0x8000_0000` (32 pages) | mapped/unmapped every soak round |
| Benchmark fault range | `0x9000_0000` (4096 pages) | demand-fault benchmark |
| Driver PML4 | heap-allocated pages | deep clone of the PML4 tree (private page tables, shared data frames) |

## Current limitations (summary)

- Per-CPU runqueues use per-CPU locks (`CPUS[cpu]`) with a switch handoff
  protocol; both BSP and APs have preemptive LAPIC timers, and process tasks
  are pinned to CPU 0 (see [SMP](smp.md)).
- Process manager is minimal: kernel create/start/wait/reap plus user
  `SYS_SPAWN`/`SYS_WAIT`/`SYS_EXIT`; no fork/exec. `Process` values are boxed
  in the process map to keep BTreeMap insertion off the kernel stack.
- Heap is a first-fit free-list, not a slab allocator.
- No network driver; virtio-blk is legacy PCI I/O port based.
- `map_page` supports 4 KiB leaves and splits 2 MiB huge pages on demand.
- Security hardening and remaining gaps: see [Security](security.md).
