# Modules

## Module map (`src/`)

| Module | Responsibility |
|---|---|
| `main.rs` | Entry `kernel_main`, boot sequence, global handles, self-test driver, panic handler |
| `boot.rs` | Parse PVH `hvm_start_info` (memory map, RSDP) |
| `cpu.rs` | CPUID check + enable SMEP/SMAP; `stac`/`clac` helpers |
| `frame.rs` | 4 KiB physical frame bitmap allocator |
| `gdt.rs` | Rust GDT rebuild + 64-bit TSS + `set_rsp0` |
| `harden.rs` | Kernel image W^X + low-1 MiB NX + `set_page_rx` for AP trampoline |
| `paging.rs` | Page tables: `PFlags`, `PageTable`, `PageManager` (map/unmap/translate, clones) |
| `heap.rs` | Kernel heap (`KernelHeap`, `GlobalAlloc`) |
| `memops.rs` | Freestanding `memset`/`memcpy`/`memmove`/`memcmp`/`strlen` |
| `serial.rs` | COM1 16550 UART, atomic line lock, `kprint!`/`kprintln!` |
| `spin.rs` | IRQ-safe spinlock `Mutex<T>` |
| `acpi.rs` | RSDP → RSDT/XSDT → MADT parse; CPU and LAPIC list |
| `idt.rs` | IDT, exception stubs, `exc_dispatch`, fault containment hooks |
| `pic.rs` | Mask the legacy 8259 PIC |
| `lapic.rs` | LAPIC mapping/enable, time/vector programming, PIT calibration, INIT/SIPI |
| `smp.rs` | Per-CPU structs (GS base, current task, in_sched), AP bring-up, AP timer + entry `ap_main` |
| `preempt.rs` | Timer trap frame, naked ISR stub, `timer_c`, per-CPU `TIMER_TICKS` |
| `preempt_test.rs` | T8 (preemption) and T9 (multi-CPU) self-tests |
| `percpu_test.rs` | T17 per-CPU scheduler workers across online CPUs |
| `aptimer_test.rs` | T18 AP timer preemption test (CPU1-pinned spinners) |
| `sched.rs` | `Arc<Task>` kernel stacks, per-CPU locked queues/affinity/stealing, switch handoff, preemption, kill |
| `syscall.rs` | `syscall`/`sysret` entry, MSR setup, dispatcher, `jump_to_user` |
| `process.rs` | Process manager: boxed `Process` map, per-process PML4, state/exit code, per-process IPC rings, wait/reap |
| `process_test.rs` | T15 (process lifecycle) and T16 (user `SYS_SPAWN`/`SYS_WAIT`) |
| `user_test.rs` | T11: CPL=3 code blob, user page mapping, pointer-range guard |
| `ipc.rs` | `Msg`, SPSC `Ring<N>`, kernel/user rings, T10 benchmark |
| `tsc.rs` | TSC read and PIT-calibrated frequency |
| `virtio_blk.rs` | Legacy virtio-blk driver, async block API, driver task, T12–T14 |
| `bench.rs` | `bench` feature: syscall, context-switch, page-fault benchmarks |
| `soak.rs` | `soak` feature: continuous churn loop with leak/heartbeat checks |
| `test.rs` | `isa-debug-exit` helpers: `ok()`, `fail()`, `check()` |

## Kernel files (`kernel/`)

| File | Purpose |
|---|---|
| `boot.s` | PVH/Multiboot entry: zero `.bss`, build 1 GiB identity map, enter long mode, call `kernel_main` |
| `ap_trampoline.s` | 16→32→64-bit trampoline copied to 0x8000 for AP bring-up |
| `task_switch.s` | `switch_to(prev, next)`: save/restore callee-saved regs, swap RSP and CR3 |
| `linker.ld` | ELF layout: load at 1 MiB, PVH note segment, text/rodata/data/bss |
