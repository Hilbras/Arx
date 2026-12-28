# Reference

Quick-reference values collected from the source.

## Memory map and addresses

| Item | Value | Source |
|---|---|---|
| Kernel physical load address | `0x100000` | `kernel/linker.ld` |
| Boot identity map | 0..1 GiB, 2 MiB huge pages | `kernel/boot.s` |
| Frame size | 4096 | `frame.rs` |
| Frame bitmap | 512 KiB in `.bss` (`[u64; 65536]`) | `main.rs` |
| Heap size / virtual base | 16 MiB @ `0x1_0000_0000` | `heap.rs`, `main.rs` |
| LAPIC virtual window | `0x1_0100_0000` (2 pages) | `lapic.rs` |
| AP trampoline physical | `0x8000` (SIPI vector 8) | `build.rs`, `smp.rs` |
| AP control block physical | `0x5000` | `smp.rs` |
| Per-CPU slots physical | `0x6000 + 64*n` | `smp.rs` |
| User code / stack / msg | `0x400000` / `0x401000` / `0x403000` | `user_test.rs` |
| User stack top | `0x402000` | `user_test.rs` |
| T2 test mapping | `0x8000_0000` | `main.rs` |
| Soak scratch | `0x8000_0000` (32 pages) | `soak.rs` |
| Benchmark fault region | `0x9000_0000` (4096 pages) | `bench.rs` |

## Ports and I/O

| Thing | Value |
|---|---|
| COM1 data / LSR | `0x3F8` / `0x3F8 + 5` |
| PIC master / slave IMR | `0x21` / `0xA1` |
| PCI config address / data | `0xCF8` / `0xCFC` |
| `isa-debug-exit` | `0xF4` (write 33 = pass, 66 = fail) |
| PIT channel 0 / 2, mode | `0x40` / `0x42`, command `0x43` |
| PIT gate / speaker port | `0x61` |
| Legacy virtio-blk PCI IDs | vendor `0x1AF4`, device `0x1001` |
| Virtio BAR0 registers | host features `0x00`, guest `0x04`, queue PFN `0x08`, queue num `0x0C`, queue sel `0x0E`, notify `0x10`, status `0x12`, ISR `0x13`, config `0x14` |

## MSRs

| Name | Address | Use |
|---|---:|---|
| `IA32_APIC_BASE` | `0x1B` | LAPIC physical base (mask `0xFFFF_F000`) |
| `EFER` | `0xC000_0080` | LME bit 8, NXE bit 11, SCE bit 0 |
| `STAR` | `0xC000_0081` | syscall/sysret selectors |
| `LSTAR` | `0xC000_0082` | syscall entry |
| `SFMASK` | `0xC000_0084` | flags cleared on syscall entry |
| `IA32_GS_BASE` | `0xC000_0101` | per-CPU struct pointer |

## LAPIC registers (offsets from mapped base)

| Register | Offset |
|---|---:|
| ID | `0x20` |
| EOI | `0xB0` |
| SIVR (spurious vector) | `0xF0` |
| LVT timer | `0x320` |
| Timer initial count | `0x380` |
| Timer current count | `0x390` |
| Divide config (DCR) | `0x3E0` |
| ICR low / high | `0x300` / `0x310` |
| Version | `0x30` |

Timer vector is 32; periodic timer uses DCR `/16` (`0xB`) and periodic bit 17.

## Syscalls

| Number | Name |
|---:|---|
| 1 | `SYS_WRITE` |
| 2 | `SYS_IPC_SEND` |
| 3 | `SYS_IPC_RECV` |
| 4 | `SYS_EXIT` |
| 5 | `SYS_BENCH` (`bench` feature) |
| 6 | `SYS_TEST_EXIT` |

Return value `u64::MAX` signals an error.

## GDT selectors

| Selector | Description |
|---:|---|
| `0x00` | null |
| `0x08` | 64-bit kernel code |
| `0x10` | 64-bit kernel data |
| `0x18` | 64-bit code alias (IDT) |
| `0x20` | user code (DPL=3) |
| `0x28` | user data (DPL=3) |

## Constants

| Name | Value |
|---|---|
| `HVM_MAGIC` (PVH) | `0x336ec578` |
| `AP_MAGIC` | `0x4F47_5041` ("APGO") |
| `KERNEL_STACK_SIZE` | 16 KiB |
| `MAX_REGIONS` (boot memmap) | 128 |
| `BLOCK_SLOTS` | 8 |
| `SUBMIT_FAILED` | `u64::MAX` |
| `SECTOR_SIZE` | 512 |
| `SYSCALL_ITERS` | 2000 |
| `PF_PAGES` | 4096 |
| `SYSCALL_ERR` | `u64::MAX` |
| `EXIT_OK` / `EXIT_FAIL` bytes | 33 / 66 (QEMU exit 67 / 133) |

## Test selection (`Cargo.toml`)

| Feature | Modules enabled | Effect |
|---|---|---|
| default | none | normal boot, self-tests, T11 exits |
| `bench` | `bench` | benchmarks + `BENCH arx ...` lines |
| `soak` | `soak` | continuous churn instead of T11 exit |

## Self-test summary

| ID | Name | Key assertion |
|---|---|---|
| T1 | frame alloc/free | freed frame is reused |
| T2 | map/unmap/translate | correct PA, write-through, unmap clears |
| T3 | heap basics | Box/Vec/String work |
| T4 | heap stress | 2000 random alloc/free rounds |
| T5 | heap leak check | used < 1 MiB after drops |
| T6 | #DE via IDT | handler runs and resumes |
| T7 | round-robin | 3 tasks × 100 yields |
| T8 | timer preemption | two spinners progress |
| T9 | SMP | `CPUS_ONLINE >= 2` |
| T10 | IPC rings | 20000 round-trips, < 100 µs |
| T11 | CPL=3 syscall | write + register preservation + exit |
| T12 | virtio-blk | checksum write/read round-trip |
| T13 | async block API | submit/wait completion ring |
| T14 | driver isolation | fault contained, core survives |
