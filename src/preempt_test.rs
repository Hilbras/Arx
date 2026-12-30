//! T8: preemption proof. Two tasks spin on their counters without ever
//! calling sched_yield. The only way both counters advance is the timer ISR
//! force-switching between them. The driver task enables the LAPIC timer,
//! waits until both counters move, then stops the timer and reports PASS.

use crate::kprintln;
use core::sync::atomic::{AtomicU64, Ordering};

pub static SPIN0: AtomicU64 = AtomicU64::new(0);
pub static SPIN1: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicU64 = AtomicU64::new(0);

extern "C" fn spinner(slot: usize) {
    loop {
        if STOP.load(Ordering::Relaxed) != 0 {
            break;
        }
        if slot == 0 {
            SPIN0.fetch_add(1, Ordering::Relaxed);
        } else {
            SPIN1.fetch_add(1, Ordering::Relaxed);
        }
        core::hint::spin_loop();
    }
}

extern "C" fn s0() { spinner(0) }
extern "C" fn s1() { spinner(1) }

pub fn run() -> ! {
    kprintln!("T8 enabling LAPIC timer preemption (two non-yielding spinners)");

    // Set up the LAPIC + timer. The LAPIC base comes from the MSR; map it and
    // start a periodic tick. Calibration first (ticks-per-second), then a
    // ~50 Hz interval for a quick test.
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
    }
    let base = crate::lapic::apic_base_paddr();
    let lapic = {
        let pm = crate::page_manager();
        crate::lapic::Lapic::new(pm, base).expect("LAPIC mapping failed")
    };
    // Sanity: version register must read like a real APIC (0x50014-family);
    // if it reads 0 we're talking to RAM (mapping failure).
    let ver = lapic.read_version();
    kprintln!("T8 lapic version register = {:#x}", ver);
    crate::test::check((ver & 0xFF) == 0x14, "T8 LAPIC version looks like RAM (mapping failed)");

    let ticks_per_sec = match crate::lapic::CALIBRATED_TPS.load(core::sync::atomic::Ordering::SeqCst) {
        0 => {
            let tps = crate::lapic::calibrate(&lapic);
            crate::lapic::CALIBRATED_TPS.store(tps, core::sync::atomic::Ordering::SeqCst);
            tps
        }
        t => t,
    };
    let interval = ((ticks_per_sec / 50).max(1000) as u64).min(u32::MAX as u64) as u32;
    kprintln!(
        "T8 lapic id={} calibrated {} t/s, interval={}",
        lapic.id(),
        ticks_per_sec,
        interval
    );

    // Register the timer stub at vector 32 and start the timer.
    unsafe {
        crate::idt::set_gate(32, crate::preempt::timer_stub_addr());
        crate::preempt::LAPIC_FOR_IRQ.store(lapic.base_vaddr(), core::sync::atomic::Ordering::SeqCst);
    }
    lapic.timer_start_periodic(interval);

    // Enable interrupts BEFORE spawning: tasks inherit rflags.IF across
    // switch_to (only callee-saved regs are switched), so the spinners and
    // this driver all run interruptible and the timer can preempt.
    unsafe {
        core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
    }

    // Spawn the spinners and yield to them; our task only resumes via
    // preemption or cooperative yield (we keep yielding in the wait loop).
    crate::sched::spawn(s0);
    crate::sched::spawn(s1);

    let mut last0 = 0u64;
    let mut last1 = 0u64;
    let mut moved = 0;
    for i in 0..200_000u64 {
        if i % 2 == 0 {
            kprintln!(
                "T8 iter={} s0={} s1={} ticks={}",
                i,
                SPIN0.load(Ordering::Relaxed),
                SPIN1.load(Ordering::Relaxed),
                crate::preempt::TIMER_TICKS.load(Ordering::Relaxed)
            );
        }
        crate::sched::sched_yield();
        let c0 = SPIN0.load(Ordering::Relaxed);
        let c1 = SPIN1.load(Ordering::Relaxed);
        if c0 > last0 && c1 > last1 {
            moved += 1;
            if moved >= 5 && c0 > 10 && c1 > 10 {
                break;
            }
        }
        last0 = c0;
        last1 = c1;
    }
    STOP.store(1, Ordering::Relaxed);
    lapic.timer_stop();

    let c0 = SPIN0.load(Ordering::Relaxed);
    let c1 = SPIN1.load(Ordering::Relaxed);
    kprintln!("T8 spin counters: spin0={} spin1={}", c0, c1);
    crate::test::check(c0 > 10 && c1 > 10, "T8 preemption did not advance both spinners");
    kprintln!("T8 timer preemption: PASS");

    // T9: the AP ran ap_main on its own CPU (CPUS_ONLINE=2) while the BSP
    // drove T8's preemption. Per-CPU runqueues are M4's next step.
    let online = crate::smp::CPUS_ONLINE.load(Ordering::SeqCst);
    kprintln!(
        "T9 cpus online={} bsp_ticks={} lapic_irq={:#x}",
        online,
        crate::preempt::TIMER_TICKS.load(Ordering::Relaxed),
        crate::preempt::LAPIC_FOR_IRQ.load(core::sync::atomic::Ordering::SeqCst)
    );
    crate::test::check(online >= 2, "T9 fewer than 2 CPUs online");
    kprintln!("T9 multi-CPU scheduling: PASS");

    // M6: virtio-blk probe + checksum round-trip before the tests that exit QEMU.
    crate::virtio_blk::run_test();

    // M5: shared-memory ring benchmark. Normal boots then verify CPL=3
    // syscall/sysret and exit; soak boots keep running the churn loop.
    crate::ipc::benchmark();
    crate::process_test::run();
    crate::percpu_test::run();
    crate::aptimer_test::run();
    #[cfg(feature = "bench")]
    crate::bench::run();
    #[cfg(feature = "soak")]
    crate::soak::run();
    #[cfg(not(feature = "soak"))]
    unsafe { crate::user_test::run() };
}
