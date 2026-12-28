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
          |            kernel core (CPL=0, BSP)               |
          |                                                   |
          |  sched      tasks, kernel stacks, round-robin     |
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

1. Initialise COM1, install the kernel GDT + TSS (`gdt::init`), print the banner.
2. Parse the PVH boot info (`boot::parse`), print usable RAM regions.
3. Choose the frame span above `__bss_end`, initialise the bitmap allocator.
4. Reserve and zero the 16 MiB heap backing frames.
5. Allocate a new PML4, copy the boot identity map entry, switch CR3.
6. Initialise per-CPU state (BSP), allocate the per-CPU slot, install
   `syscall` MSRs.
7. Map the heap at 4 GiB, initialise `KERNEL_HEAP`.
8. Parse ACPI (RSDP from PVH) to find the MADT and LAPIC base.
9. Mask the PIC, install the IDT.
10. Bring up APs listed as enabled in the MADT.
11. Run self-tests T1–T14; on success continue into T7–T9 scheduling tests,
    virtio-blk tests, IPC benchmark, and finally the CPL=3 user task which
    exits QEMU with `TEST RESULT: PASS` (exit 67).

With `--features bench` the flow additionally runs benchmarks before exiting.
With `--features soak` it enters the soak loop instead of the user task.

## Address space layout

| Region | Virtual/physical | Notes |
|---|---|---|
| Kernel load | physical `0x100000` | linker script `. = 1M` |
| Boot identity map | virtual 0..1 GiB = physical 0..1 GiB | 2 MiB huge pages, inherited by the new PML4 |
| Kernel image | identity mapped | `.text`, `.rodata`, `.data`, `.bss`; end at `__bss_end` |
| Frame bitmap | in `.bss` | `static mut BITMAP: [u64; 65536]` = 512 KiB, covers 2 GiB of frames |
| Frame span | e.g. `0x25f000..` | largest usable region above `__bss_end` |
| Kernel heap | virtual `0x1_0000_0000` (4 GiB), 16 MiB | backed by reserved physical frames |
| LAPIC window | virtual `0x1_0100_0000` | maps 2 pages of LAPIC MMIO, `NO_CACHE | NO_EXEC` |
| User test pages | `0x400000` code, `0x401000` stack, `0x403000` msg | mapped with `USER` in the shared PML4 |
| Soak scratch | `0x8000_0000` (32 pages) | mapped/unmapped every soak round |
| Benchmark fault range | `0x9000_0000` (4096 pages) | demand-fault benchmark |
| Driver PML4 | heap-allocated frame | clone of the current PML4 with the same shared lower tables |

## Current limitations (summary)

- One global runqueue protected by a spinlock; APs come online but do not
  schedule tasks (see [SMP](smp.md)).
- User mode is a mapped test task in the shared PML4, not a per-process
  address space.
- Heap is a first-fit free-list, not a slab allocator.
- No network driver; virtio-blk is legacy PCI I/O port based.
- `map_page` supports 4 KiB leaves and splits 2 MiB huge pages on demand.
- Security hardening and remaining gaps: see [Security](security.md).
