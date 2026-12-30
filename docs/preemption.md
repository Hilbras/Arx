# Preemption

## Preemptive scheduling

`preempt_tick(frame)` runs from the timer ISR:

- skips if this CPU's `in_sched` flag is set (critical section);
- locks this CPU's `CPUS[cpu]` mutex (no global scheduler lock) and increments
  the current task's `ticks`, `TIMER_TICKS` and `PER_CPU_TIMER_TICKS[cpu]`;
- picks the next `Ready` task for this CPU (local queue first, then steals a
  `CPU_ANY`/CPU-affine task);
- installs it as `current`, moves the interrupted task to `pending_prev`,
  updates `PerCpu.current_task`/`kernel_rsp`, and calls
  `switch_to(prev, next)`;
- when a task is resumed, `finish_handoff()` makes the previous task `Ready`
  (or drops it if `Finished`) before returning through `timer_c` and the ISR
  stub's pops + `iretq`.

Both the BSP and each AP arm their local LAPIC timer at ~50 Hz from the shared
calibration. T8 proves BSP preemption; T18 proves CPU1 (AP) preemption. If no
other task is ready, the current task stays `Running` and the ISR returns to
it.

