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
- `queue: Vec<SlotId>` is a FIFO round-robin run queue; `current` is the
  running task's slot.
- `SCHED: Mutex<SchedState>` — one global spinlock.

Tasks are spawned from `fn()` items, or with one `u64` argument via
`spawn_with_arg`/`spawn_with_arg_pml4` (`task_entry_arg`, argument in `r13`;
used by the process manager).

## Spawning

- `spawn(f: fn()) -> u64`: uses `paging::current_pml4()`.
- `spawn_with_pml4(f: fn(), pml4: u64) -> u64`: task switches to this PML4 on
  entry (used by the isolated block driver).
- `spawn_with_arg(f: fn(u64), arg, pml4)` / `spawn_with_arg_pml4` place the
  argument in `r13` and return to `task_entry_arg`.
- `Task::spawn(id, f, pml4)` builds the initial stack image exactly as
  `switch_to` expects:

```
top - 8 (aligned)  <- entry
entry-48  r12 <- fn pointer
entry-40  r13 = 0
entry-32  r14 = 0
entry-24  r15 = 0
entry-16  rbp = 0
entry-8   rbx = 0
entry     retaddr = task_entry
```

`rsp = entry - 48`. On first switch, `switch_to` pops the saved registers
and `ret`s into `task_entry`.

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

## Cooperative scheduling

`sched_yield()`:

- enters an RAII critical section (`SchedCrit`, `IN_SCHED` flag) so the timer
  ISR does not preempt while the scheduler lock is held;
- locks `SCHED`, rotates the queue skipping `Finished` tasks (reaping them
  from the arena), picks the next `Ready` / `Running` task;
- updates `current`, `CURRENT_SLOT`, `CURRENT_TASK_ID`;
- drops the lock, sets `SCHED_LOCK_HELD = false`, then `cli` **before**
  clearing `IN_SCHED`;
- calls `switch_to(prev, next)`;
- on resume, re-enables interrupts (`sti`).

If no other task is ready, a live caller simply continues; a finished current
task idles with `sti; hlt`.

`sched_start()` is called once from the test driver: it marks the abandoned
boot frame `Finished`, sets the first queued task `Running`, and switches to
it via `switch_to_boot` (using a static dummy `prev` array). It never returns.

Preemption is covered in [Preemption](preemption.md).

## Kill paths

- `kill_task(id)`: marks another task `Finished` under `SCHED` (returns false
  for current task or unknown id). The next yield reaps its stack.
- `kill_current_task() -> !`: marks current `Finished`, yields, and halts if
  it ever returns. Used from the T14 exception path.

## Scheduler-related exports

| Item | Purpose |
|---|---|
| `spawn`, `spawn_with_pml4` | create tasks |
| `sched_yield`, `sched_start` | cooperative scheduling entry points |
| `preempt_tick` | timer-ISR preemption |
| `kill_task`, `kill_current_task` | termination |
| `current_task_id`, `ticks`, `current_stack_top` | introspection / syscall |
| `timer_isr_addr` | legacy helper exposing the timer ISR |
| `SCHED_LOCK_HELD`, `CURRENT_TASK_ID`, `TICKS` | diagnostics |

## Scheduling self-tests

- **T7** — three worker tasks each increment a counter and yield 100 times;
  the driver verifies all counters reach 100 (round-robin progress).
- **T8** — two spinner tasks never yield; the LAPIC timer ISR must preempt
  them for both counters to advance.
- **T9** — AP bring-up verified (`CPUS_ONLINE >= 2`).
- **T15** — process lifecycle: create user process, run at CPL=3,
  `SYS_EXIT(42)`, wait/reap verifies the exit code.
- **T16** — nested lifecycle: a user process calls `SYS_SPAWN` on an embedded
  child blob, `SYS_WAIT` returns the child's exit code 7, and the parent exits
  7.

See [SMP](smp.md) for why APs do not schedule tasks yet.
