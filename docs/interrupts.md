# Interrupts & Timer

## IDT (`src/idt.rs`)

- 256 16-byte gate entries in `static mut IDT`.
- Gate encoding: interrupt gate (`0x8E`), DPL 0, selector `0x08`.
- `init()` installs stubs for vectors 0–31 and executes `lidt`.
- Vector 32 is installed in `main.rs` via `idt::set_gate(32, preempt::timer_stub_addr())`
  before AP bring-up (main calibrates the LAPIC once and stores `CALIBRATED_TPS`;
  T8 reuses the calibration and starts the BSP timer).

### Stub protocol

Each vector has a naked stub:

- `stub_noerr!` — vectors without CPU error code: `RDI = RSP` (frame),
  `ESI = vector`, `EDX = 0`, call `exc_dispatch`.
- `stub_err!` — vectors with error code: pop error into `RDX`, `RDI = RSP`,
  `ESI = vector`, call `exc_dispatch`.
- In both, if the handler ever returns, the stub does `cli; hlt; jmp`.

`InterruptFrame` is the CPU-pushed part: `rip, cs, rflags, rsp, ss`.

### `exc_dispatch`

- **T14 hook**: if the faulting vector is 14 (`#PF`), the driver task id is
  armed (`DRIVER_FAULT_TASK`) and `DRIVER_FAULT_PENDING` is set, and the
  current task matches, it prints the containment PASS line, sets
  `DRIVER_FAULTED`, and calls `sched::kill_current_task()`.
- Otherwise prints a register/exception dump over serial, including CR2/CR3
  and a decoded page-fault cause, then halts.
- **CPL=3 fault**: if `frame.cs & 3 == 3`, prints `USER EXCEPTION <vec>` (plus
  CR2 for #PF) and calls `sched::kill_current_task()`; other tasks continue.
  Requires the TSS RSP0 set before user entry (see [Syscalls & User Mode](user-mode.md)).
- **T6 hook**: if `EXC_TEST_PENDING` is set, prints `T6 #DE caught by IDT: PASS`
  and jumps into `run_self_tests_resume()` to continue the suite.

### `bench` feature #PF stub

When compiled with `feature = "bench"`, vector 14 is a custom stub that saves
GPRs, calls `pf_dispatch(&frame, error)`, and `iretq`s. `pf_dispatch` asks
`bench::handle_page_fault()` to resolve a demand fault; if it returns false,
it falls through to `exc_dispatch` (fatal dump).

## PIC

`src/pic.rs` masks all lines on the master (`0x21`) and slave (`0xA1`) 8259
PIC controllers. This prevents SeaBIOS's IRQ0→vector 8 mapping from colliding
with exception gates. LAPIC is the only interrupt source used.

## LAPIC (`src/lapic.rs`)

- Base physical address read from `IA32_APIC_BASE` MSR `0x1B`.
- `Lapic::new(pm, paddr)` maps two pages at `0x1_0100_0000` with
  `PRESENT | WRITABLE | NO_CACHE | NO_EXEC`, then enables the LAPIC via
  `enable()` (`0x1FF` to SIVR `0xF0`). Each AP maps the same window and calls
  `enable()` on its own LAPIC before arming its timer.
- Register offsets: ID `0x20`, EOI `0xB0`, SIVR `0xF0`, LVT timer `0x320`,
  timer initial count `0x380`, current count `0x390`, DCR `0x3E0`,
  ICR low `0x300`, ICR high `0x310`.
- `timer_start_periodic(ticks)`: masks LVT, sets DCR `/16` (`0xB`), sets
  initial count, then unmasks LVT with vector 32 and periodic bit 17 set.
- `send_init_to(apic_id)` / `send_sipi_to(apic_id, vector)` use the xAPIC
  ICR registers (physical destination mode, assert, edge).
- `calibrate(lapic)`: runs the LAPIC timer at `/16` against a ~50 ms PIT
  channel-2 one-shot, computes ticks/second (`elapsed * 20`). Result is cached
  in `CALIBRATED_TPS`; main calibrates once before AP bring-up and each AP
  arms its own timer with the same interval.
- `wait_us(us)`: busy-wait via PIT channel 0 one-shot (`~1.193 MHz`).

### Timer interrupt path (`src/preempt.rs`)

```
timer_stub (naked):
  push rax..r15 (15 GPRs)
  call timer_c(&TrapFrame)   ; EOI + sched::preempt_tick, may switch away
  pop r15..rax
  iretq
```

- `timer_c` writes EOI to `LAPIC_FOR_IRQ`, then calls
  `sched::preempt_tick(frame)`.
- Because `preempt_tick` may context-switch away, the interrupted task's
  stack pointer is saved by `switch_to`; when it is later resumed, execution
  returns inside `timer_c` and the stub pops the trap frame and `iretq`s.
- `TIMER_TICKS` counts all delivered timer interrupts; per-CPU counts live in
  `PER_CPU_TIMER_TICKS[cpu]` (CPU 0 = BSP, CPU 1+ = APs; also used by soak to
  assert the BSP timer has not stalled).

## TSC calibration (`src/tsc.rs`)

- `read()` uses `rdtsc`.
- `hz()` lazily calibrates against a PIT channel-2 interval (`~50 ms`),
  multiplying measured ticks by 20. Used by benchmarks to convert TSC ticks
  to nanoseconds.

## Self-test touchpoints

- **T6**: `div ecx` with `ecx = 0` triggers `#DE`; `EXC_TEST_PENDING` lets
  `exc_dispatch` resume the test suite.
- **T8**: enables the LAPIC timer at ~50 Hz (`tps / 50`), spawns two
  non-yielding spinner tasks, and asserts both counters advance — proof that
  the timer ISR force-preempts.
- **T9**: asserts `CPUS_ONLINE >= 2`.
