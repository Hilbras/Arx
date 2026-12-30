//! M7 soak: continuous allocator, mapping, scheduler, and IPC churn.
//! Enabled by `--features soak`; never exits, prints periodic heartbeats.

use crate::kprintln;
use crate::paging::PFlags;
use core::sync::atomic::{AtomicU64, Ordering};

static WORKER_TICKS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

const SOAK_VADDR: u64 = 0x0000_8000_0000;

fn worker(slot: usize) {
    loop {
        WORKER_TICKS[slot].fetch_add(1, Ordering::Relaxed);
        crate::sched::sched_yield();
        core::hint::spin_loop();
    }
}

extern "C" fn w0() { worker(0) }
extern "C" fn w1() { worker(1) }
extern "C" fn w2() { worker(2) }
extern "C" fn w3() { worker(3) }

fn churn_frames(round: u64) {
    let pm = crate::page_manager();
    let frames = crate::frame_allocator();
    let mut held = [0u64; 32];
    for (i, h) in held.iter_mut().enumerate() {
        *h = unsafe { (*frames).alloc_frame() }
            .unwrap_or_else(|| crate::test::fail("M7 soak frame alloc failed"));
        let va = SOAK_VADDR + i as u64 * 0x1000;
        pm.map_page(va, *h, PFlags::PRESENT | PFlags::WRITABLE | PFlags::NO_EXEC)
            .unwrap_or_else(|| crate::test::fail("M7 soak map failed"));
        unsafe {
            let p = va as *mut u64;
            core::ptr::write_volatile(p, round ^ i as u64);
            crate::test::check(
                core::ptr::read_volatile(p) == (round ^ i as u64),
                "M7 soak mapped write/read mismatch",
            );
        }
    }
    for (i, h) in held.iter().enumerate() {
        let va = SOAK_VADDR + i as u64 * 0x1000;
        pm.unmap_page(va);
        unsafe { (*frames).free_frame(*h) };
    }
}

fn churn_ipc(round: u64) {
    for i in 0..64u64 {
        let seq = round.wrapping_mul(64) + i;
        crate::test::check(
            crate::ipc::send_to_kernel(crate::ipc::Msg { seq, payload: i }),
            "M7 soak IPC ring full",
        );
        let m = crate::ipc::recv_from_kernel()
            .unwrap_or_else(|| crate::test::fail("M7 soak IPC ring empty"));
        crate::test::check(m.seq == seq, "M7 soak IPC seq mismatch");
    }
}

fn churn_tasks(round: u64) {
    let before: u64 = WORKER_TICKS.iter().map(|c| c.load(Ordering::Relaxed)).sum();
    let ids = [
        crate::sched::spawn(w0),
        crate::sched::spawn(w1),
        crate::sched::spawn(w2),
        crate::sched::spawn(w3),
    ];
    for _ in 0..32 {
        crate::sched::sched_yield();
    }
    // Randomized kill: XOR-shift picks 1-2 survivors to terminate.
    let mut seed = round.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    seed ^= seed << 13;
    seed ^= seed >> 7;
    let kills = 1 + (seed & 1);
    for j in 0..kills {
        crate::sched::kill_task(ids[(seed >> (j + 2)) as usize & 3]);
    }
    for _ in 0..64 {
        crate::sched::sched_yield();
    }
    let after: u64 = WORKER_TICKS.iter().map(|c| c.load(Ordering::Relaxed)).sum();
    crate::test::check(after > before, "M7 soak no scheduler progress");

    // Reap all four. Keeping survivors would grow the heap across 24h; random
    // mid-flight kills above already exercise the task-kill path.
    for id in ids {
        crate::sched::kill_task(id);
    }
    for _ in 0..32 {
        crate::sched::sched_yield();
    }
}

pub fn run() -> ! {
    kprintln!("M7 soak starting (feature=soak, no exit)");
    let frames = crate::frame_allocator();
    // Warm page-table allocations once; steady-state frame count excludes them.
    churn_frames(0);
    let baseline = unsafe { (*frames).frames_used() };

    // T8 stops the timer before virtio/ipc/soak. Rearm periodic preemption
    // from the mapping T8 installed; LAPIC_FOR_IRQ stays valid and untouched.
    let lapic_vaddr = crate::preempt::LAPIC_FOR_IRQ.load(Ordering::SeqCst);
    crate::test::check(lapic_vaddr != 0, "M7 soak LAPIC_FOR_IRQ missing");
    let tps = crate::lapic::CALIBRATED_TPS.load(Ordering::SeqCst);
    crate::test::check(tps != 0, "M7 soak LAPIC calibration missing");
    let interval = ((tps / 50).max(1000).min(u32::MAX as u64)) as u32;
    let lapic = crate::lapic::Lapic::from_vaddr(lapic_vaddr);
    lapic.timer_start_periodic(interval);
    unsafe { core::arch::asm!("sti", options(nomem, nostack, preserves_flags)) };
    let mut last_bsp_ticks = crate::preempt::PER_CPU_TIMER_TICKS[0].load(Ordering::Relaxed);

    let mut round = 0u64;
    loop {
        round += 1;

        churn_frames(round);
        churn_ipc(round);
        churn_tasks(round);

        if round % 64 == 0 {
            let used = unsafe { (*frames).frames_used() };
            let total = unsafe { (*frames).frames_total() };
            let (heap_used, heap_allocs, heap_frees) = crate::heap::KERNEL_HEAP.stats();
            let timer_ticks = crate::preempt::TIMER_TICKS.load(Ordering::SeqCst);
            let bsp_ticks = crate::preempt::PER_CPU_TIMER_TICKS[0].load(Ordering::Relaxed);
            kprintln!(
                "SOAK epoch={} frames={}/{} heap={} allocs={} frees={} worker_ticks={} timer_ticks={}",
                round,
                used,
                total,
                heap_used,
                heap_allocs,
                heap_frees,
                WORKER_TICKS.iter().map(|c| c.load(Ordering::Relaxed)).sum::<u64>(),
                timer_ticks
            );
            crate::test::check(used == baseline, "M7 soak frame leak");
            crate::test::check(heap_used < 1024 * 1024, "M7 soak heap leak");
            crate::test::check(bsp_ticks > last_bsp_ticks, "M7 soak timer ticks stalled");
            last_bsp_ticks = bsp_ticks;
        }
        crate::sched::sched_yield();
    }
}
