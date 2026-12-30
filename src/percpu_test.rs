//! T17: per-CPU scheduler. Four `spawn_any` workers are spread across the
//! online CPUs; each records which CPU it ran on. Both CPU 0 and CPU 1 must
//! make progress and workers must finish once STOP is set.

use crate::kprintln;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static CPU_MASK: AtomicU64 = AtomicU64::new(0);
static WORK: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn worker() {
    let cpu = crate::smp::cpu_id().min(63);
    CPU_MASK.fetch_or(1u64 << cpu, Ordering::SeqCst);
    while !STOP.load(Ordering::Relaxed) {
        WORK.fetch_add(1, Ordering::Relaxed);
        crate::sched::sched_yield();
    }
    DONE.fetch_add(1, Ordering::SeqCst);
}

pub fn run() {
    kprintln!("T17 spawning CPU-agnostic scheduler workers...");
    CPU_MASK.store(0, Ordering::SeqCst);
    WORK.store(0, Ordering::SeqCst);
    DONE.store(0, Ordering::SeqCst);
    STOP.store(false, Ordering::SeqCst);
    for _ in 0..4 {
        crate::sched::spawn_any(worker);
    }

    let mut spins = 0u64;
    while spins < 2_000_000 {
        if (CPU_MASK.load(Ordering::SeqCst) & 0b11) == 0b11
            && WORK.load(Ordering::SeqCst) >= 20
        {
            break;
        }
        spins += 1;
        crate::sched::sched_yield();
    }
    STOP.store(true, Ordering::SeqCst);
    // Workers must terminate (task_finish_current + Finished-task handoff).
    let mut drains = 0u64;
    while DONE.load(Ordering::SeqCst) < 4 && drains < 1_000_000 {
        drains += 1;
        crate::sched::sched_yield();
    }

    let mask = CPU_MASK.load(Ordering::SeqCst);
    let work = WORK.load(Ordering::SeqCst);
    let done = DONE.load(Ordering::SeqCst);
    kprintln!("T17 cpu_mask={:#x} work={} done={} spins={}", mask, work, done, spins);
    crate::test::check(
        (mask & 0b11) == 0b11,
        "T17 workers did not run on both CPUs",
    );
    crate::test::check(work >= 20, "T17 workers made too little progress");
    crate::test::check(done == 4, "T17 workers did not finish");
    kprintln!("T17 per-CPU scheduling: PASS");
}
