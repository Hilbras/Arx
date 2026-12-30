//! T18: AP timer preemption. Two CPU1-pinned spinners never yield; both
//! counters can only advance if CPU1's LAPIC timer interrupt preempts them.

use crate::kprintln;
use core::sync::atomic::{AtomicU64, Ordering};

static SPIN_A: AtomicU64 = AtomicU64::new(0);
static SPIN_B: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicU64 = AtomicU64::new(0);

extern "C" fn spin_a() {
    while STOP.load(Ordering::Relaxed) == 0 {
        SPIN_A.fetch_add(1, Ordering::Relaxed);
        core::hint::spin_loop();
    }
    DONE.fetch_add(1, Ordering::SeqCst);
}

extern "C" fn spin_b() {
    while STOP.load(Ordering::Relaxed) == 0 {
        SPIN_B.fetch_add(1, Ordering::Relaxed);
        core::hint::spin_loop();
    }
    DONE.fetch_add(1, Ordering::SeqCst);
}

pub fn run() {
    kprintln!("T18 AP timer preemption (two non-yielding CPU1 spinners)");
    let online = crate::smp::CPUS_ONLINE.load(Ordering::SeqCst);
    crate::test::check(online >= 2, "T18 fewer than 2 CPUs online");

    SPIN_A.store(0, Ordering::SeqCst);
    SPIN_B.store(0, Ordering::SeqCst);
    DONE.store(0, Ordering::SeqCst);
    STOP.store(0, Ordering::SeqCst);
    let before = crate::preempt::PER_CPU_TIMER_TICKS[1].load(Ordering::Relaxed);

    crate::sched::spawn_with_affinity(spin_a, 1);
    crate::sched::spawn_with_affinity(spin_b, 1);

    let deadline = crate::tsc::read().saturating_add(crate::tsc::hz());
    while crate::tsc::read() < deadline {
        let a = SPIN_A.load(Ordering::Relaxed);
        let b = SPIN_B.load(Ordering::Relaxed);
        let ticks = crate::preempt::PER_CPU_TIMER_TICKS[1].load(Ordering::Relaxed);
        if a > 10 && b > 10 && ticks > before {
            break;
        }
        crate::sched::sched_yield();
    }
    STOP.store(1, Ordering::SeqCst);
    // Wait (bounded) for both spinners to exit after the next preemption.
    let drain = crate::tsc::read().saturating_add(crate::tsc::hz() / 2);
    while DONE.load(Ordering::SeqCst) < 2 && crate::tsc::read() < drain {
        crate::sched::sched_yield();
    }

    let a = SPIN_A.load(Ordering::Relaxed);
    let b = SPIN_B.load(Ordering::Relaxed);
    let ticks = crate::preempt::PER_CPU_TIMER_TICKS[1].load(Ordering::Relaxed);
    kprintln!("T18 spin_a={} spin_b={} cpu1_timer_ticks={}..{}", a, b, before, ticks);
    crate::test::check(a > 10 && b > 10, "T18 AP timer did not preempt both spinners");
    crate::test::check(ticks > before, "T18 CPU1 received no timer interrupts");
    crate::test::check(DONE.load(Ordering::SeqCst) == 2, "T18 CPU1 spinners did not exit");
    kprintln!("T18 AP timer preemption: PASS");
}
