# Scheduling

## Task model (`src/sched.rs`)

```rust
#[repr(C)]
pub struct Task {
    pub id: u64,
    pub rsp: u64,     // offset 8  — hard-coded in task_switch.s
    pub pml4: u64,    // offset 16 — hard-coded in task_switch.s
    state: AtomicU8,  // Ready / Running / Finished
    pub stack: Box<[u8]>,
    ticks: AtomicU64,
    pub affinity: u32,
}
```

- `TaskState`: `Ready`, `Running`, `Finished`; stored as an `AtomicU8` so
  per-CPU locks can update it through `Arc<Task>`.
- Two compile-time assertions pin `rsp` at offset 8 and `pml4` at offset 16
  (assembly contract).
- Every task has a 32 KiB kernel stack (`KERNEL_STACK_SIZE = 32 * 1024`)
  allocated from the kernel heap.
- Tasks are heap-allocated `Arc<Task>` values owned by a CPU queue, a CPU
  `current` slot, or that CPU's `pending_prev` handoff slot.
- Task ids come from a global `NEXT_TASK_ID: AtomicU64` (starts at 1).
- `affinity`: `0..MAX_CPUS` pins a task to a CPU; `CPU_ANY = u32::MAX` allows
  any online CPU.

Tasks are spawned from `fn()` items, or with one `u64` argument via
`spawn_with_arg`/`spawn_with_arg_pml4` (`task_entry_arg`, argument in `r13`;
used by the process manager).

## Per-CPU scheduler state

There is **no global scheduler lock**. Each CPU has its own
`Mutex<CpuSched>` (`CPUS[cpu]`, `MAX_CPUS = 32`):

```rust
struct CpuSched {
    queue: Vec<Arc<Task>>,        // Ready tasks, FIFO round-robin
    current: Option<Arc<Task>>,   // running task (not in queue)
    pending_prev: Option<Arc<Task>>, // previous task of the latest switch
}
```

- Hot paths (`sched_yield`, `preempt_tick`) lock only the local CPU's mutex.
- Spawned tasks go to their affinity CPU, or for `CPU_ANY` to the least-loaded
  online CPU (scanning from `SPAWN_RR`, rotating on ties).
- If a CPU has no local Ready task, it steals one Ready `CPU_ANY` (or
  CPU-affine to itself) task by locking one victim CPU queue at a time — no
  two CPU locks are held simultaneously, so cross-CPU lock ordering cannot
  deadlock.
- Default `spawn`/`spawn_with_pml4`/`spawn_with_arg*` pin to CPU 0 (BSP) so
  process and user-transition tests stay deterministic.
- `spawn_any` / `spawn_with_arg_any` create `CPU_ANY` tasks for multi-CPU work
  (T17).

## Spawning

- `spawn(f: fn()) -> u64`: uses `paging::current_pml4()`, CPU 0 affinity.
- `spawn_any(f: fn()) -> u64`: uses `paging::current_pml4()`, `CPU_ANY`.
- `spawn_with_pml4(f: fn(), pml4: u64) -> u64`: task switches to this PML4 on
  entry (used by the isolated block driver), CPU 0 affinity.
- `spawn_with_arg(f, arg)` / `spawn_with_arg_pml4(f, arg, pml4)` place the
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
and `ret`s into the entry trampoline; the trampoline calls
`sched_after_switch()` (which finalizes the previous task's handoff) before
invoking the task function.

## Context switch (`kernel/task_switch.s`)

`switch_to(prev: *mut Task, next: *mut Task)`:

1. pushes `rbx, rbp, r15, r14, r13, r12` onto the current stack;
2. stores `rsp` at `prev + 8`;
3. loads `rsp` from `next + 8`;
4. loads `cr3` from `next + 16` (task's PML4);
5. pops `r12..rbx`;
6. `ret` to the saved return address (`task_entry` for a new task, or the
   instruction after `call switch_to` for a resumed task).

### Switch handoff (no premature stealing)

A leaving task is **not** put back in the queue before `switch_to` saves its
`rsp`. Instead, under the local CPU lock:

1. pop `next` from the local queue (or steal it);
2. `prev = current.replace(next)`;
3. mark `next` `Running`, update `PerCpu.kernel_rsp` / `PerCpu.current_task`
   (and `TSS.RSP0` on CPU 0);
4. move `prev` into `pending_prev`;
5. drop the lock, `cli`, switch.

When the newly resumed task continues (immediately after `switch_to` returns,
or via `sched_after_switch` for a fresh task), it calls `finish_handoff()` on
the current CPU: `pending_prev` is set `Ready` and pushed to that CPU's queue,
or dropped if it became `Finished` (e.g. `kill_current_task`). This guarantees
a remote CPU can never steal a task whose context save is still in flight, and
that a Finished task's stack is freed only after the switch has completed.

`set_active_stack(cpu, task)` updates this CPU's `PerCpu.kernel_rsp`,
`PerCpu.current_task`, and (CPU 0 only) `TSS.RSP0`.

## Cooperative scheduling

`sched_yield()` runs on the calling CPU:

- enters an RAII critical section (`SchedCrit`, per-CPU `PerCpu.in_sched`) so
  the timer ISR does not preempt while scheduler state is being manipulated;
- selects the next Ready task from the local queue, or steals one;
- installs it as `current` and moves the previous task to `pending_prev`;
- masks interrupts (`cli`) **before** clearing `in_sched`, then calls
  `switch_to(prev, next)`;
- on resume, calls `finish_handoff()` on the current CPU (the task may have
  been migrated to another CPU while suspended) and re-enables interrupts.

If no other task is ready, a live caller simply continues; a finished current
task idles with `sti; hlt`.

`sched_start()` is called once on the BSP: takes CPU 0's first Ready task as
`current`, sets it `Running`, and switches to it via `switch_to_boot` (static
dummy `prev`). It never returns.

`ap_start()` is called by each secondary CPU after loading the kernel GDT,
IDT, and `cpu::init()` and arming its calibrated LAPIC timer: it creates a
CPU-affine `ap_idle` task (spin + `sched_yield` loop), marks it `Running`, sets
`current[cpu]`, and switches to it with a per-CPU dummy `prev`. Both BSP and
APs are preemptive via vector 32; T17 and T18 exercise per-CPU scheduling and
AP timer preemption.

Preemption is covered in [Preemption](preemption.md).

## Kill paths

- `kill_task(id)`: scans online CPU queues; removes a queued Ready task with
  that id (dropping its stack once the lock is released). A task currently
  running on any CPU is refused (`false`).
- `kill_current_task() -> !`: marks the calling CPU's current task `Finished`,
  yields, and halts if it ever returns. Used from `T14`/process exit paths.

## Scheduler-related exports

| Item | Purpose |
|---|---|
| `spawn`, `spawn_any`, `spawn_with_pml4`, `spawn_with_affinity` | create tasks |
| `spawn_with_arg`, `spawn_with_arg_pml4`, `spawn_with_arg_any` | create tasks with one u64 argument |
| `sched_yield`, `sched_start`, `ap_start` | scheduling entry points (BSP / AP) |
| `preempt_tick` | timer-ISR preemption |
| `kill_task`, `kill_current_task` | termination |
| `current_task_id`, `ticks`, `current_stack_top` | introspection / syscall |
| `timer_isr_addr` | legacy helper exposing the timer ISR |
| `TICKS` | legacy tick diagnostic |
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
  7. (`Process` values are boxed in the process map so BTreeMap insertion does
  not consume the kernel stack on the syscall path.)
- **T17** — per-CPU scheduler: four `spawn_any` workers must make progress on
  both CPU 0 and CPU 1 (`cpu_mask == 0x3`), then all four must finish after
  `STOP` (`done == 4`), exercising cross-CPU queues and Finished-task handoff.
- **T18** — AP timer preemption: two non-yielding CPU1-pinned spinners must
  both advance, and `PER_CPU_TIMER_TICKS[1]` must increase; then both exit
  after `STOP`.

See [SMP](smp.md) for AP bring-up and per-CPU limits.
