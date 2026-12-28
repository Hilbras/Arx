//! M7 microbenchmarks. Enabled by `--features bench`; exits through the normal
//! T11 path after printing `BENCH` lines for the comparison table.

use crate::kprintln;
use crate::paging::PFlags;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const SYSCALL_ITERS: u64 = 2_000;
pub static SYSCALL_START: AtomicU64 = AtomicU64::new(0);

const PF_BASE: u64 = 0x0000_9000_0000;
const PF_PAGES: usize = 4096;
static PF_ACTIVE: AtomicBool = AtomicBool::new(false);
static PF_COUNT: AtomicU64 = AtomicU64::new(0);
static mut PF_FRAMES: [u64; PF_PAGES] = [0; PF_PAGES];

static SWITCHES: AtomicU64 = AtomicU64::new(0);
static WORKERS_DONE: AtomicU64 = AtomicU64::new(0);

pub fn mark_syscall_start() {
    SYSCALL_START.store(crate::tsc::read(), Ordering::SeqCst);
}

pub fn report_syscall() {
    let ticks = crate::tsc::read().wrapping_sub(SYSCALL_START.load(Ordering::SeqCst));
    let ns = (ticks as u128 * 1_000_000_000 / crate::tsc::hz() as u128) / SYSCALL_ITERS as u128;
    kprintln!(
        "BENCH arx syscall_ns={} iterations={} ticks={}",
        ns,
        SYSCALL_ITERS,
        ticks
    );
    crate::test::check(ns < 100_000, "BENCH syscall round-trip too slow");
}

fn switch_worker(n: u64) {
    for _ in 0..n {
        SWITCHES.fetch_add(1, Ordering::Relaxed);
        crate::sched::sched_yield();
    }
    WORKERS_DONE.fetch_add(1, Ordering::SeqCst);
}

fn sw0() { switch_worker(5_000) }
fn sw1() { switch_worker(5_000) }

fn benchmark_switches() {
    SWITCHES.store(0, Ordering::SeqCst);
    WORKERS_DONE.store(0, Ordering::SeqCst);
    let target = 10_000u64;
    let start = crate::tsc::read();
    crate::sched::spawn(sw0);
    crate::sched::spawn(sw1);
    for _ in 0..1_000_000 {
        if WORKERS_DONE.load(Ordering::SeqCst) == 2 {
            break;
        }
        crate::sched::sched_yield();
    }
    let ticks = crate::tsc::read().wrapping_sub(start);
    crate::test::check(
        WORKERS_DONE.load(Ordering::SeqCst) == 2,
        "BENCH context-switch workers did not finish",
    );
    crate::test::check(SWITCHES.load(Ordering::SeqCst) == target, "BENCH switch count mismatch");
    let ns = ticks as u128 * 1_000_000_000 / crate::tsc::hz() as u128;
    let rate = target as u128 * 1_000_000_000 / ns;
    kprintln!(
        "BENCH arx ctxsw_per_s={} switches={} ns={}",
        rate,
        target,
        ns
    );
}

/// Return true when a #PF was a benchmark demand fault and has been resolved.
pub fn handle_page_fault() -> bool {
    if !PF_ACTIVE.load(Ordering::SeqCst) {
        return false;
    }
    let addr: u64;
    unsafe { core::arch::asm!("mov {}, cr2", out(reg) addr, options(nostack)) };
    let off = addr.wrapping_sub(PF_BASE);
    if off % 4096 != 0 || off / 4096 >= PF_PAGES as u64 {
        return false;
    }
    let idx = (off / 4096) as usize;
    let frame = unsafe { (*crate::frame_allocator()).alloc_frame() }
        .unwrap_or_else(|| crate::test::fail("BENCH page-fault alloc failed"));
    let prev = crate::page_manager().map_page(
        addr,
        frame,
        PFlags::PRESENT | PFlags::WRITABLE | PFlags::NO_EXEC,
    );
    crate::test::check(prev.unwrap_or(0) == 0, "BENCH page-fault page already mapped");
    unsafe {
        let slots = core::ptr::addr_of_mut!(PF_FRAMES);
        (*slots)[idx] = frame;
    }
    PF_COUNT.fetch_add(1, Ordering::SeqCst);
    true
}

fn benchmark_page_faults() {
    let frames = unsafe { crate::frame_allocator() };
    let pm = crate::page_manager();
    let flags = PFlags::PRESENT | PFlags::WRITABLE | PFlags::NO_EXEC;

    // Pre-create parent page tables so timed faults only allocate leaf frames.
    for i in 0..PF_PAGES {
        let addr = PF_BASE + i as u64 * 4096;
        let frame = unsafe { (*frames).alloc_frame() }
            .unwrap_or_else(|| crate::test::fail("BENCH page-fault warm alloc failed"));
        let _ = pm.map_page(addr, frame, flags);
        unsafe { core::ptr::write_volatile(addr as *mut u64, i as u64) };
        pm.unmap_page(addr);
        unsafe { (*frames).free_frame(frame) };
    }

    PF_COUNT.store(0, Ordering::SeqCst);
    PF_ACTIVE.store(true, Ordering::SeqCst);
    let start = crate::tsc::read();
    for i in 0..PF_PAGES {
        let addr = PF_BASE + i as u64 * 4096;
        unsafe { core::ptr::write_volatile(addr as *mut u64, 0xA5A5_0000 | i as u64) };
    }
    let ticks = crate::tsc::read().wrapping_sub(start);
    PF_ACTIVE.store(false, Ordering::SeqCst);

    let count = PF_COUNT.load(Ordering::SeqCst);
    crate::test::check(count == PF_PAGES as u64, "BENCH page-fault count mismatch");
    let slots = unsafe { core::ptr::addr_of_mut!(PF_FRAMES) };
    for i in 0..PF_PAGES {
        let addr = PF_BASE + i as u64 * 4096;
        let got = unsafe { core::ptr::read_volatile(addr as *const u64) };
        if got != (0xA5A5_0000 | i as u64) {
            crate::kprintln!(
                "BENCH pf mismatch i={} addr={:#x} got={:#x} want={:#x} frame={:#x}",
                i,
                addr,
                got,
                0xA5A5_0000 | i as u64,
                unsafe { (*slots)[i] }
            );
            crate::test::fail("BENCH page-fault data mismatch");
        }
        pm.unmap_page(addr);
        unsafe { (*frames).free_frame((*slots)[i]) };
    }

    let ns = ticks as u128 * 1_000_000_000 / crate::tsc::hz() as u128 / PF_PAGES as u128;
    let rate = 1_000_000_000 / ns;
    kprintln!(
        "BENCH arx pagefault_ns={} pagefaults_per_s={} faults={}",
        ns,
        rate,
        count
    );
}

pub fn run() {
    benchmark_switches();
    benchmark_page_faults();
}
