# Preemption

## Preemptive scheduling

`preempt_tick(frame)` runs from the timer ISR:

- skips if `IN_SCHED` is set (critical section);
- locks `SCHED`, increments the current task's `ticks` and `TIMER_TICKS`;
- picks the next `Ready` or other `Running` task (same rotation logic);
- reaps `Finished` tasks other than the current one;
- demotes the interrupted task to `Ready`;
- if another task exists, updates `current` and calls `switch_to(prev, next)`;
  when this task is later resumed, execution returns through `timer_c` and the
  ISR stub restores the interrupted context.

If no other task is ready, the current task stays `Running` and the ISR
returns to it.

