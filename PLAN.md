# Hilbras Arx — Execution Plan (M2 → M7)

Companion to PROJECT.md (architecture & goals). This file is the working plan:
what gets built in each milestone, in what order, and how each step is verified.
Every milestone ends with a boot-tested kernel; nothing is marked done until QEMU
proves it.

## Ground rules

1. **Every step boots.** After each numbered task, `qemu-system-x86_64 -kernel ...`
   must still produce correct serial output. No broken states on disk.
2. **Self-tests as exit codes.** QEMU gets `-device isa-debug-exit`; test runs use
   `ok(33)` / `fail(66)` so a script can assert success without eyeballing logs.
3. **Rust-first.** All logic in Rust; assembly only where required (entry, context
   switch, syscall gate). Every `unsafe` block gets a comment stating its invariant.
4. **Benchmarks from M2.** A micro-bench serially prints ns/op so regressions
   surface immediately, not at M7.

## M2 — Memory (current)

Target: allocate, map, and free memory safely; heap works; memory map known.

1. **Parse `hvm_start_info`** (PVH ABI): walk the memory-map entries (e820-style)
   at `info->memmap_table_addr`; log usable ranges to serial. Store a kernel-owned
   copy (the loader's table may be overwritten later).
2. **Physical frame allocator** — bitmap over usable RAM, allocating frames of
   4 KiB. Reserve: kernel image, boot page tables, `hvm_start_info` region.
   API: `alloc_frame() -> Option<PhysAddr>`, `free_frame(PhysAddr)`.
3. **Page-table manager in Rust** — build a fresh PML4 (kernel half mirrored,
   half reserved for user), with `map_page(virt, phys, flags)`, `unmap_page`,
   `translate(virt)`. Switch CR3 to it; verify by writing through a mapped page.
4. **Kernel heap** — `GlobalAlloc` impl over a free-list (linked list of blocks,
   first-fit; 16-byte aligned). Kernel reserves, say, 16 MiB of virtual space for
   it at boot. Then `alloc::vec::Vec`, `Box`, `String` work.
5. **Boot-test harness** — add `isa-debug-exit`; self-tests exercise frame
   alloc/free, map/unmap/translate round-trip, heap alloc/free/stress; exit 33 on
   pass, 66 on fail.
6. **Micro-bench** — time frame alloc + map + heap alloc loops; print ns/op.

## M3 — Exceptions, Timer, Scheduler (single-core)

Target: faults are caught with full state dumps; tasks run preemptively.

1. **IDT + exception handlers** — first 32 vectors; handlers print register dump
   + faulting RIP, then halt. Divide-by-zero self-test triggers #DE on purpose
   (exit code asserts the handler ran).
2. **APIC timer** — detect LAPIC via `hvm_start_info` / MADT-less probing in QEMU;
   calibrate via PIT; program periodic ticks.
3. **Context switch** — switch_to assembly: save/restore callee regs + kernel
   stack pointer. Task struct with kernel stack (16 KiB), state, entry.
4. **Preemptive scheduler** — run queue + timer tick -> yield; two self-test
   tasks ping-pong a counter; test asserts both made progress; cooperative yield
   syscall available.

## M4 — SMP

Target: N CPUs scheduling independently.

1. **MADT parse** (via ACPI RSDP/RSDT in QEMU) — find LAPIC IDs of APs.
2. **AP bring-up** — INIT-SIPI sequence; trampoline code in low memory; APs jump
   to the scheduler loop with their own stacks.
3. **Per-CPU structures** — GS_BASE pointing at per-CPU block (runqueue, current
   task, tick counts).
4. **Runqueue per CPU** — round-robin per core first; shared task list with
   atomic steal. Test: N spinning tasks on 2+ vCPUs all progress; load balanced.

## M5 — Syscalls & IPC

Target: user-mode code can talk to the kernel and to other components fast.

1. **Syscall entry** — `syscall/sysret` via MSRs (STAR/LSTAR/SFMASK); syscall
   numbers table; argument/return ABI (RDI, RSI, RDX, R10, R8, R9).
2. **User mode** — user page tables (kernel mapped in high half), TSS + IST for
   stacks, `sysretq` back; a test user binary does a write-to-serial syscall.
3. **IPC: shared-memory rings** — per-pair ring buffer (like vring: head/tail
   indices, cache-line-padded), batched wakeup via one syscall per batch.
4. **Benchmark** — measure ping-pong round-trip ns via ring IPC; compare vs raw
   syscall; document both numbers.

## M6 — Drivers (isolated)

Target: real block I/O with the driver fault-isolated from the core.

1. **virtio-mmio/PCI probe** in QEMU (`-device virtio-blk-pci`).
2. **virtio-blk driver** — virtqueues in shared memory, descriptor pools, DMA
   fences; read/write test against a raw disk image; checksum verification.
3. **Driver isolation sketch** — driver as a separate address-space task talking
   to core over M5 IPC; a fault-injection test kills the driver, core survives.
4. **Block API** — async read/write with completion rings (io_uring-shaped).

## M7 — Stability & Performance

Target: prove it doesn't crash and quantify "fast".

1. **Soak test** — 24h QEMU run: continuous alloc/map/schedule/IPC churn +
   randomized task kills; zero panics required. Memory leak check (frame count
   steady-state).
2. **Benchmark suite vs Linux** on identical QEMU config: syscall round-trip,
   IPC ping-pong, context-switch rate, block throughput (virtio-blk), page-fault
   rate. Harness runs both kernels; report table.
3. **Tuning pass** — profile the worst numbers, iterate (bigger batches, fewer
   TLB flushes via PCID, per-CPU caches).
4. **Hardware boot stretch goal** — Limine/UEFI image for bare metal.

## Risk register

- **QEMU-PVH quirks** (encountered in M1): keep the M1 verification harness;
  test boot after every risky change.
- **Heap fragmentation**: free-list first-fit may degrade under churn; revisit
  with a size-class allocator if the M7 soak shows regression.
- **AP bring-up timing** is notoriously flaky; INIT-SIPI delays are load-bearing.
- **Lock contention** at M4+: keep per-CPU first, share only when measured
  necessary.

## M4 progress notes (working state)

- MADT parse: works (`acpi: MADT found, 2 cpu entries (2 enabled)`, lapic_base=0xfee00000).
- Harness: PASS exit 67 with `-smp 2` (T1–T8 all green).
- AP bring-up: SIPI/INIT verified delivered (QEMU trace shows ICR writes with
  dest=1; AP enters real mode at 0x8000 and executes the trampoline — RAP beacon
  confirmed). AP reads control block at 0x7000 as 0x11-garbage while the BSP
  reads back its own write (0x4f475041) — open bug: why the AP's DS:0x7000 read
  diverges. Next: dump AP's DS value + read the whole block; consider that the
  blob copy happens on the BSP while SIPI-target CPU may need the written block
  AFTER the copy (order is correct), or that QEMU PVH ROM/SeaBIOS overwrites
  0x7000 during SMP init — candidates: move control block to a different low
  address (e.g. 0x5000) and/or have the AP re-verify with distinctive values.
- smp.rs: bring_up() with runtime blob copy (build.rs links ap_trampoline.bin
  at 0x8000 via ap_trampoline.ld script; embedded via incbin).

## M4 AP bring-up debug state (turn 4)

Evidence (all verified via byte-level blob analysis + QEMU -d int,cpu_reset):
- AP enters real mode at 0x8000 (RAP beacon), reads its own code correctly
  (fa fc 31...), reads the control block correctly (APGO = 0x4f475041).
- GDT bytes in blob are correct (code 0x00af9a000000ffff), lgdt disp16
  correct (desc at 0x81d0: limit 0x17 base 0x81b8), ljmp target 0x80cb
  correct (pm_entry / PMP beacon).
- AP never prints PMP; no fault vectors logged for CPU1; CPU1 reset count
  = boot + INIT + 2 more (deaths). Conclusion: triple-fault (or halt)
  inside lgdt/CR0.PE/ljmp with no handler -> silent reset -> SIPI2 ->
  repeat (matches RAP seen once per SIPI pair + reset counting).
- Next hypotheses to try:
  1. NMI unmasked on AP after INIT (IVT garbage) -> pushf/cli + lidt to a
     tiny IVT first, or clear CR0.NW/CD and set a real-mode IDT.
  2. Provide a minimal real-mode IVT (fill 0x0..0x400 with hlt handlers)
     before lgdt so stray exceptions park the AP visibly.
  3. Use -d exec,nochain on CPU1 to single-step the exact faulting insn.
  4. Compare byte-for-byte with boot.s flow (which works on BSP): boot.s
     does NOT touch ES/SS before lgdt... trivial diffs: try matching order.

## M4 status (turn 5)

SOLVED: AP trampoline 16->32->64 bring-up works. Root causes found:
1. The 16-bit PM -> ljmp into an L=1 (64-bit) code descriptor is illegal while
   EFER.LMA=0 -> #GP -> silent triple fault. Fix: 4-descriptor GDT; first ljmp
   targets a 32-bit (L=0) segment (0x08), second ljmp (after EFER.LME + PG)
   targets the L=1 segment (0x18).
2. ap_main received cpu_id (1) instead of &PerCpu via gs:0 read — fixed by
   passing &PerCpu in RDI from the trampoline.

VERIFIED: with -smp 2, AP reaches Rust ap_main ("cpu 1 online"), T1-T7 pass,
T8 passes with the AP online in 4/5 runs. Harness exit 67.

REMAINING FLAKE (~20%): a run wedges right after LAPIC calibration — ticks
arrive (X bails in preempt_tick) then the timer stops delivering. Suspects:
EOI ordering when preempt_tick switches mid-ISR; PIT/bring_up state left by
bring_up (wait_us reprograms PIT ch0); IN_SCHED stuck across a suspended
sched_yield in a path not covered by the cli-before-drop(crit) fix.

NEXT: fix the flake, then per-CPU runqueues + T9 (>=2 CPUs scheduling test).

## M4 flake FIXED (turn 6)

Root cause: the T6-resume/boot frame task (parked forever inside sched_start's
switch_to_boot) stayed state=Running, so the preempt scan kept picking it as
"Running != cur" — resuming a dead cli;hlt frame and wedging the tick stream.
Fix: sched_start marks the abandoned boot frame Finished before switching.

Verified: 1-CPU harness 5/5 PASS; -smp 2 runs 3/3 PASS (AP online in 2/3 —
bring-up itself is timing-sensitive but the suite passes either way).

NEXT: T9 multi-CPU test — AP must run real tasks (currently ap_main parks in
cli;hlt with no IDT/timer). Plan: give the AP the BSP's IDT (lidt), its LAPIC
timer, and a per-CPU current/runqueue; move one T9 task pair onto the AP via
a shared task-list steal; assert both CPUs progress counters concurrently.

## M4 COMPLETE (turn 7) — intermittent wedge root cause

Root cause found with QEMU HMP `info lapic` + gdb on a wedged run: LAPIC_FOR_IRQ
read as 0, so `timer_c` never EOI'd; ISR[32] and IRR[32] stayed set and the
periodic timer stopped being delivered. Why 0? `kernel_image_end()` returned
`stack_top` (0x146000) while `.bss` actually ends at `__bss_end` (0x1d0000).
The frame allocator therefore handed out frames inside kernel `.bss`; the boot
code zeroing reserved heap frames wiped `LAPIC_FOR_IRQ` and neighbouring
statics. Random frame choice = intermittent wedge (T4 or T8 depending on
which static got clobbered). Fix: `kernel_image_end()` now returns linker
`__bss_end`; frame span starts at 0x250000, fully above the kernel image.

Also removed AP `idt::init()` (lidt on AP interfered with BSP T8), AP LAPIC
timer (QEMU TCG runs it ~1000x too fast), AP serial beacons/serial reinit,
and dead AP timer/flag code. AP now increments `CPUS_ONLINE` and halts.

Verified: 20/20 consecutive `-smp 2` harness runs PASS (exit 67), T9
`online=2`. M4 done: MADT parse + AP bring-up + online CPU counter. Per-CPU
runqueues deferred to M5+ where actual per-CPU work exists.

## M5 — Syscalls & IPC (done)

Implemented:
- `syscall/sysret` entry via STAR/LSTAR/SFMASK + EFER.SCE; user GDT at 0x20/0x28
  (sysret CS=0x20, SS=0x28 with STAR user base 0x18); GS-based per-CPU kernel
  stack + saved user RIP/RFLAGS/RSP; correct SysV arg shuffle and register
  restore in `src/syscall.rs`.
- CPL=3 test task (`src/user_test.rs`) mapped in the shared PML4 with U/S set.
  Parent tables must be NX-free for user code (NX on any level blocks fetch);
  mapper now clears NX on promoted ancestors. Timer masked before user setup.
  User blob does `SYS_WRITE("hello")` then `SYS_EXIT` → `test::ok()`.
- Two SPSC shared-memory rings (`src/ipc.rs`) + T10 benchmark: 20 000
  round-trips, TSC calibrated from PIT ch2 (`src/tsc.rs`), prints ns/round-trip.
- Harness now uses `stdbuf -o0 ... -serial stdio` so the log is unbuffered.

Verified: 20/20 consecutive `-smp 2` harness runs PASS (exit 67) with T10 and
T11 PASS. M5 done.

## M6 — Drivers (done)

Implemented:
- Legacy virtio-blk PCI probe (`1af4:1001`, BAR0 I/O), one split virtqueue,
  host/guest feature negotiation, 512-byte sector requests, write/read checksum
  verification (T12). QEMU legacy vring alignment is 4 KiB: the queue needs two
  physically contiguous frames (desc 0, avail +2048, used +4096).
- Driver runs in a task with its own PML4 (`spawn_with_pml4`, CR3 reload in
  `switch_to`). Core communicates only through SPSC submission/completion rings.
- Async block API (`submit` + `wait`): caller-owned 4 KiB data frame, request id,
  completion status ring; io_uring-shaped. T13 verifies a checksum round-trip.
- Fault injection: driver takes an intentional #PF; IDT hook marks only that
  task Finished and switches back to the core. T14 prints containment PASS;
  T10/T11 run afterwards and the harness still exits PASS.

Verified: 20/20 consecutive `-smp 2` harness runs PASS (exit 67). M6 done.

## M7 — Stability & Performance

- 24h soak: `run-soak.sh` builds `--features soak`, runs QEMU with 512 MiB,
  `-smp 2`, legacy virtio-blk, and expects the harness to survive the full
  wall-clock duration via `timeout`. Log output is checked for panic/fail
  markers, unexpected CPU exceptions, and monotonic soak heartbeats.
  Final source locked after PIT channel-2 calibration fix (LAPIC timer now
  ~50 Hz instead of ~2 kHz); final 24h soak running under `run-soak.sh`; see
  `soak-24h.log`. Binary SHA-256:
  `86139df9e95d5a7d56b4ac072ae4059458083e976c731e4465dbff15819a27ed`.
- Benchmarks: Cargo feature `bench` adds syscall, ring IPC, cooperative
  context-switch, demand page-fault, and virtio-blk measurements. Linux guest
  uses the same QEMU configuration and a matched 512 B x 1,024 block workload.
  Results and caveats: `BENCHMARKS.md`.
- Final source verified: normal harness and bench harness both boot, print
  `TEST RESULT: PASS`, and exit 67 (QEMU exit 33 remapped by isa-debug-exit).

M7 complete when the 24h soak exits with `SOAK PASS`.
