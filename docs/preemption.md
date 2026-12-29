# Preemption

## Preemptive scheduling

`preempt_tick(frame)` runs from the timer ISR:

- skips if this CPU's `in_sched` flag is set (critical section);
- locks `SCHED`, increments the current task's `ticks` and `TIMER_TICKS`;
- picks the next `Ready` task for this CPU (same rotation logic, with
  `CPU_ANY` stealing as in `sched_yield`);
- reaps `Finished` tasks other than the current one;
- demotes the interrupted task to `Ready`;
- if another task exists, updates `current[cpu]`, `PerCpu.current_task`, and
  calls `switch_to(prev, next)`; when this task is later resumed, execution
  returns through `timer_c` and the ISR stub restores the interrupted context.

Only the BSP's LAPIC timer is armed; AP tasks are cooperative for now (see
[SMP](smp.md)). If no other task is ready, the current task stays `Running`
and the ISR returns to it.

