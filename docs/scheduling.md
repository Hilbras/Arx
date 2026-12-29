# Scheduling

## Task model (`src/sched.rs`)

```rust
#[repr(C)]
pub struct Task {
    pub id: u64,
    pub rsp: u64,     // offset 8  — hard-coded in task_switch.s
    pub pml4: u64,    // offset 16 — hard-coded in task_switch.s
    pub state: TaskState,
    pub stack: Box<[u8]>,
    pub ticks: u64,
    pub affinity: u32,
}
```

- `TaskState`: `Ready`, `Running`, `Finished`.
- Two compile-time assertions pin `rsp` at offset 8 and `pml4` at offset 16
  (assembly contract).
- Every task has a 32 KiB kernel stack (`KERNEL_STACK_SIZE = 32 * 1024`)
  allocated from the kernel heap (32 KiB accommodates the syscall frame plus
  `process::create`/`BTreeMap` insertion).
- Tasks live in `SchedState.arena: BTreeMap<SlotId, Box<Task>>`; `SlotId` is
  a monotonic `u64` (`next_id` starts at 1).
- `queues: [Vec<SlotId>; MAX_CPUS]` — one FIFO round-robin queue per CPU
  (`MAX_CPUS = 32`); `current: [Option<SlotId>; MAX_CPUS]` — each CPU's
  running task. One `SCHED: Mutex<SchedState>` spinlock still guards the arena
  and all per-CPU queues.
- `affinity`: `0..MAX_CPUS` pins a task to a CPU; `CPU_ANY = u32::MAX` allows
  any online CPU.

Tasks are spawned from `fn()` items, or with one `u64` argument via
`spawn_with_arg`/`spawn_with_arg_pml4` (`task_entry_arg`, argument in `r13`;
used by the process manager).

## Per-CPU placement and stealing

- `insert_task` places a task on:
  - `affinity` CPU if pinned (falls back to CPU 0 if offline);
  - otherwise the least-loaded online CPU, scanning from `rr` and rotating
    `rr` to the chosen CPU + 1 on ties.
- `take_next(s, cpu, cur, steal)` rotates this CPU's queue, skipping and
  reaping stale `Finished` entries. If nothing is runnable and `steal` is set,
  it scans the other online CPU queues and moves one `Ready` task whose
  affinity is `CPU_ANY` or matches the stealing CPU.
- Default `spawn`/`spawn_with_pml4`/`spawn_with_arg*` pin to CPU 0 (BSP) so
  existing process and user-transition tests stay deterministic.
- `spawn_any` / `spawn_with_arg_any` create `CPU_ANY` tasks for multi-CPU work
  (T17).

## Spawning

- `spawn(f: fn()) -> u64`: uses `paging::current_pml4()`, CPU 0 affinity.
- `spawn_any(f: fn()) -> u64`: uses `paging::current_pml4()`, `CPU_ANY`.
- `spawn_with_pml4(f: fn(), pml4: u64) -> u64`: task switches to this PML4 on
  entry (used by the isolated block driver), CPU 0 affinity.
- `spawn_with_arg(f: fn(u64), arg, pml4)` / `spawn_with_arg_pml4` place the
  argument in `r13` and return to `task_entry_arg` (CPU 0 affinity).
- `spawn_with_arg_any(f, arg)` places the argument in `r13` with `CPU_ANY`
  affinity.
- `Task::spawn(id, f, pml4, affinity)` builds the initial stack image exactly
  as `switch_to` expects:

```
top - 8 (aligned)  <- entry
entry-48  r12 <- fn pointer
entry-40  r13 = 0 (or the argument for task_entry_arg)
entry-32  r14 = 0
entry-24  r15 = 0
entry-16  rbp = 0
entry-8   rbx = 0
entry     retaddr = task_entry (or task_entry_arg)
```

`rsp = entry - 48`. On first switch, `switch_to` pops the saved registers
and `ret`s into the entry trampoline.

## Context switch (`kernel/task_switch.s`)

`switch_to(prev: *mut Task, next: *mut Task)`:

1. pushes `rbx, rbp, r15, r14, r13, r12` onto the current stack;
2. stores `rsp` at `prev + 8`;
3. loads `rsp` from `next + 8`;
4. loads `cr3` from `next + 16` (task's PML4);
5. pops `r12..rbx`;
6. `ret` to the saved return address (`task_entry` for a new task, or the
   instruction after `call switch_to` for a resumed task).

`task_entry` (naked): passes `r12` as `RDI`, calls `task_run`, then
`task_finish_current`; `task_run` executes `sti` and calls the task function.
`task_finish_current` marks the task `Finished` and yields; a finished task is
never resumed.

`set_active_stack(cpu, task)` updates this CPU's `PerCpu.kernel_rsp`,
`PerCpu.current_task`, and (CPU 0 only) `TSS.RSP0`.

## Cooperative scheduling

`sched_yield()` runs on the calling CPU:

- enters an RAII critical section (`SchedCrit`, per-CPU `PerCpu.in_sched`) so
  the timer ISR does not preempt while the scheduler lock is held;
- locks `SCHED`, calls `take_next(cpu, cur, steal = true)`, picks the next
  `Ready` task on this CPU (or steals one);
- updates `current[cpu]`, `PerCpu.current_task`, `PerCpu.kernel_rsp`;
- drops the lock, sets `SCHED_LOCK_HELD = false`, then `cli` **before**
  clearing `in_sched`;
- calls `switch_to(prev, next)`;
- on resume, re-enables interrupts (`sti`).

If no other task is ready, a live caller simply continues; a finished current
task idles with `sti; hlt`.

`sched_start()` is called once on the BSP from the test driver: it marks the
abandoned boot frame `Finished`, sets CPU 0's first queued task `Running`, and
switches to it via `switch_to_boot` (using a static dummy `prev` array). It
never returns.

`ap_start()` is called by each secondary CPU after loading the kernel GDT,
IDT, and `cpu::init()`: it creates a CPU-affine `ap_idle` task (a loop of
`spin_loop` + `sched_yield`), marks it `Running`, sets `current[cpu]`, and
switches to it using a per-CPU dummy `prev` array. AP tasks are cooperative:
there is no AP timer, so AP workers must call `sched_yield()` to share the
CPU.

Preemption is covered in [Preemption](preemption.md).

## Kill paths

- `kill_task(id)`: marks another task `Finished` under `SCHED` (returns false
  for the current task or an unknown id). The next yield reaps its stack.
- `kill_current_task() -> !`: marks the calling CPU's task `Finished`, yields,
  and halts if it ever returns. Used from the T14 exception path.

## Scheduler-related exports

| Item | Purpose |
|---|---|
| `spawn`, `spawn_any`, `spawn_with_pml4` | create tasks |
| `spawn_with_arg`, `spawn_with_arg_pml4`, `spawn_with_arg_any` | create tasks with one u64 argument |
| `sched_yield`, `sched_start`, `ap_start` | scheduling entry points (BSP / AP) |
| `preempt_tick` | timer-ISR preemption |
| `kill_task`, `kill_current_task` | termination |
| `current_task_id`, `ticks`, `current_stack_top` | introspection / syscall |
| `timer_isr_addr` | legacy helper exposing the timer ISR |
| `SCHED_LOCK_HELD`, `TICKS` | diagnostics |
| `MAX_CPUS`, `CPU_ANY` | per-CPU queue and affinity constants |

## Scheduling self-tests

- **T7** — three worker tasks each increment a counter and yield 100 times;
  the driver verifies all counters reach 100 (round-robin progress).
- **T8** — two spinner tasks never yield; the BSP LAPIC timer ISR must preempt
  them for both counters to advance.
- **T9** — AP bring-up verified (`CPUS_ONLINE >= 2`).
- **T15** — process lifecycle: create user process, run at CPL=3,
  `SYS_EXIT(42)`, wait/reap verifies the exit code.
- **T16** — nested lifecycle: a user process calls `SYS_SPAWN` on an embedded
  child blob, `SYS_WAIT` returns the child's exit code 7, and the parent exits
  7.
- **T17** — per-CPU scheduler: four `spawn_any` workers must make progress on
  both CPU 0 and CPU 1 (`cpu_mask == 0x3`) and stop when `STOP` is set.

See [SMP](smp.md) for AP bring-up and per-CPU limits.
