//! Hilbras Arx kernel — M2: memory management.
//!
//! Boot path: boot.s (PVH entry) brings long mode + 1 GiB identity map and calls
//! `kernel_main(hvm_start_info_paddr)`. M2 parses the boot memory map, builds a
//! bitmap frame allocator, a Rust-owned page-table tree, and a kernel heap, then
//! runs self-tests (QEMU exit 33 = pass / 66 = fail via isa-debug-exit).

#![no_std]
#![no_main]

extern crate alloc;

mod acpi;
mod boot;
mod cpu;
mod frame;
mod gdt;
mod harden;
mod heap;
mod idt;
mod ipc;
mod lapic;
mod memops;
mod sched;
mod spin;
mod paging;
mod pic;
mod preempt;
mod process;
mod process_test;
mod percpu_test;
mod aptimer_test;
mod preempt_test;
mod serial;
mod smp;
mod syscall;
mod test;
mod tsc;
mod user_test;
mod virtio_blk;
#[cfg(feature = "soak")]
mod soak;
#[cfg(feature = "bench")]
mod bench;

use core::arch::asm;
use core::panic::PanicInfo;
use core::sync::atomic::Ordering;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use frame::{FrameAlloc, FRAME_SIZE};
use paging::{PageManager, PFlags};

// ---- Multiboot2 header (kept for GRUB compatibility; QEMU uses the PVH note) --

#[repr(C, align(8))]
struct Multiboot2Header {
    magic: u32,
    arch: u32,
    length: u32,
    checksum: u32,
    req_type: u32,
    req_flags: u32,
    req_mmap: u32,
    req_end: u32,
    end_type: u32,
    end_flags: u32,
}

const MB2_MAGIC: u32 = 0xE85250D6;
const MB2_ARCH_I386: u32 = 0;
const HEADER_LEN: u32 = core::mem::size_of::<Multiboot2Header>() as u32;
const MB2_CHECKSUM: u32 =
    0u32.wrapping_sub(MB2_MAGIC).wrapping_sub(MB2_ARCH_I386).wrapping_sub(HEADER_LEN);

#[used]
#[link_section = ".multiboot_header"]
static MULTIBOOT_HEADER: Multiboot2Header = Multiboot2Header {
    magic: MB2_MAGIC,
    arch: MB2_ARCH_I386,
    length: HEADER_LEN,
    checksum: MB2_CHECKSUM,
    req_type: 1,
    req_flags: 0,
    req_mmap: 6,
    req_end: 0,
    end_type: 0,
    end_flags: 0,
};

// ---- Entry -------------------------------------------------------------------

extern "C" {
    static __bss_end: u8; // linker.ld: true end of kernel image
}

#[no_mangle]
pub extern "C" fn kernel_main(boot_info_paddr: u64) -> ! {
    unsafe { serial::init() };
    unsafe { gdt::init() };
    cpu::init();
    kprintln!("\nHilbras Arx kernel: M2 memory management");

    // 1. Parse the PVH boot info (identity map makes its physical address valid).
    let bi = unsafe { boot::parse(boot_info_paddr) }
        .unwrap_or_else(|| test::fail("hvm_start_info magic mismatch"));
    kprintln!("boot: {} memory regions", bi.nr_regions);
    for r in bi.usable_regions() {
        kprintln!(
            "  usable RAM: {:#x}..{:#x} ({} KiB)",
            r.start,
            r.end,
            (r.end - r.start) / 1024
        );
    }

    // 2. Frame allocator over the largest usable region above the kernel image.
    // The bitmap lives in .bss (kernel image memory, reserved by construction):
    // 512 KiB = 4 Mi frame bits (16 GiB of 4 KiB frames); choose_span caps to it.
    const BITMAP_WORDS: usize = 1024 * 64;
    static mut BITMAP: [u64; BITMAP_WORDS] = [0; BITMAP_WORDS];
    let bitmap_bytes = core::mem::size_of::<[u64; BITMAP_WORDS]>();
    let (span_base, span_frames) =
        FrameAlloc::choose_span(&bi, kernel_image_end(), bitmap_bytes)
            .unwrap_or_else(|| test::fail("no usable RAM region above kernel"));
    let nwords = (span_frames + 63) / 64;
    let fa = unsafe {
        FrameAlloc::init(core::ptr::addr_of_mut!(BITMAP) as *mut u64, nwords, span_base, span_frames)
    };
    kprintln!(
        "frame allocator: {} frames ({:.1} MiB) from {:#x}",
        span_frames,
        span_frames as f64 * FRAME_SIZE as f64 / (1024.0 * 1024.0),
        span_base
    );

    let fa = static_cell(fa);

    // 2b. Reserve the heap's physical frames FIRST (before any page-table
    // allocation) and zero them, so zeroing can never wipe a page table that
    // was handed a frame inside this range (the M3 bug: split PTs at
    // 0x1c4000 were zeroed by the heap memset -> T2 tables corrupted).
    static mut HEAP_FRAMES: [u64; heap::HEAP_SIZE as usize / 4096] = [0; heap::HEAP_SIZE as usize / 4096];
    unsafe {
        for i in 0..(heap::HEAP_SIZE as u64 / FRAME_SIZE) {
            let pa = (*fa).alloc_frame().unwrap_or_else(|| test::fail("OOM reserving heap frames"));
            core::ptr::write_bytes(pa as *mut u8, 0, FRAME_SIZE as usize);
            HEAP_FRAMES[i as usize] = pa;
        }
    }

    // 3. Rust page-table manager inheriting the boot identity map.
    kprint!("page manager: alloc PML4... ");
    let mut pm = PageManager::new(fa).unwrap_or_else(|| test::fail("cannot alloc PML4"));
    kprintln!("pml4 at {:#x}", pm.pml4_paddr);
    unsafe {
        let e0 = crate::paging::PageTable::at(pm.pml4_paddr).entry(0);
        kprintln!("new PML4[0] = {:#x} (copy of boot identity)", e0);
    }
    kprint!("switching CR3... ");
    pm.switch_to();
    kprintln!("CR3 now = {:#x}", pm.pml4_paddr);
    set_page_manager(&mut pm);
    unsafe { harden::lock_image(&pm, fa) };
    smp::BSP_PML4.store(pm.pml4_paddr as u32, Ordering::SeqCst);
    unsafe {
        user_test::setup(&mut pm, &mut *fa);
        virtio_blk::setup(&mut *fa);
        smp::init_bsp();
        syscall::init();
    }

    // 4. Kernel heap: map 16 MiB at 16 MiB virtual, back it with frames, init.
    const HEAP_VADDR: u64 = 0x1_0000_0000; // 4 GiB — above the 1 GiB identity map
    unsafe {
        for i in 0..(heap::HEAP_SIZE as u64 / FRAME_SIZE) {
            let va = HEAP_VADDR + i * FRAME_SIZE;
            let pa = HEAP_FRAMES[i as usize];
            pm.map_page(va, pa, PFlags::PRESENT | PFlags::WRITABLE | PFlags::NO_EXEC)
                .unwrap_or_else(|| test::fail("map_page failed for heap"));
        }
        heap::KERNEL_HEAP.init(HEAP_VADDR as *mut u8, heap::HEAP_SIZE);
    }
    kprintln!("heap: {} MiB mapped at {:#x}", heap::HEAP_SIZE / (1024 * 1024), HEAP_VADDR);

    // 4b. ACPI: find the MADT and count CPUs (M4 groundwork).
    let mut madt: Option<acpi::MadtInfo> = None;
    if let Some(rsdp) = bi.rsdp_addr {
        unsafe {
            match acpi::find_madt(rsdp) {
                Some(m) => {
                    let n_enabled = m.cpus[..m.nr_cpus].iter().filter(|c| c.enabled).count();
                    kprintln!(
                        "acpi: MADT found, {} cpu entries ({} enabled), lapic_base={:#x}",
                        m.nr_cpus, n_enabled, m.lapic_base
                    );
                    madt = Some(m);
                }
                None => kprintln!("acpi: MADT not found"),
            }
        }
    }

    // 5. IDT + exception handlers (M3 start): a fault now produces a dump
    //    instead of a silent triple fault.
    pic::mask_all(); // SeaBIOS leaves IRQ0->vector8 armed; we use the LAPIC.
    unsafe { idt::init() };
    kprintln!("idt: exception gates installed");

    // 5b. SMP: bring up the APs found in the MADT (BSP = apic id 0).
    if let Some(m) = madt {
        unsafe {
            let base = m.lapic_base.max(lapic::apic_base_paddr());
            if let Some(lapic) = lapic::Lapic::new(&mut pm, base) {
                // Install the timer gate + LAPIC window and calibrate once
                // before bring-up, so APs can arm their own LAPIC timers.
                idt::set_gate(32, preempt::timer_stub_addr());
                preempt::LAPIC_FOR_IRQ.store(lapic.base_vaddr(), Ordering::SeqCst);
                let tps = lapic::calibrate(&lapic);
                lapic::CALIBRATED_TPS.store(tps, Ordering::SeqCst);
                for c in m.cpus[..m.nr_cpus].iter() {
                    if c.enabled && c.apic_id != 0 {
                        kprintln!("smp: bringing up AP apic_id={}...", c.apic_id);
                        let ok = smp::bring_up(c.apic_id, &lapic, pm.pml4_paddr, 0);
                        kprintln!("smp: AP {} entered={}", c.apic_id, ok);
                    }
                }
            }
        }
        kprintln!("smp: online cpus = {}", smp::CPUS_ONLINE.load(Ordering::SeqCst));
    }

    // 6. Self-tests.
    run_self_tests(fa, &mut pm);

    kprintln!("M2 OK — entering idle loop");
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// Hand the allocator out as a 'static reference. Single-core M2: the only
/// aliases are main + PageManager, used sequentially; M4 wraps it in a spinlock.
/// Storage is uninitialized until static_cell writes it exactly once; access
/// afterwards is only through the returned pointer.
static mut FRAME_ALLOC_STORE: core::mem::MaybeUninit<FrameAlloc> = core::mem::MaybeUninit::uninit();

fn static_cell(fa: FrameAlloc) -> *mut FrameAlloc {
    unsafe {
        let cell = core::ptr::addr_of_mut!(FRAME_ALLOC_STORE);
        core::ptr::write(cell.cast::<FrameAlloc>(), fa);
        cell.cast::<FrameAlloc>()
    }
}

/// M7 soak needs the same allocator the boot path owns. Storage is written
/// exactly once by `static_cell` before any task runs.
pub fn frame_allocator() -> *mut FrameAlloc {
    core::ptr::addr_of_mut!(FRAME_ALLOC_STORE).cast::<FrameAlloc>()
}

/// Physical end of the kernel image. Must be __bss_end: Rust statics (bitmap,
/// HEAP_FRAMES, IDT, scheduler/LAPIC statics) live in .bss *after* boot.s's
/// stack, so using stack_top lets the frame allocator hand out kernel .bss.
fn kernel_image_end() -> u64 {
    core::ptr::addr_of!(__bss_end) as u64
}

// ---- Global page-manager handle (single-core: set once at boot) ------------

static PAGE_MANAGER: spin::Mutex<usize> = spin::Mutex::new(0); // *mut PageManager as usize

fn set_page_manager(pm: &mut PageManager) {
    *PAGE_MANAGER.lock() = pm as *mut PageManager as usize;
}

/// Borrow the boot page manager. Caller must be in task context with no other
/// borrow active (single-core invariant until M4).
pub fn page_manager() -> &'static mut PageManager {
    let addr = *PAGE_MANAGER.lock();
    unsafe { &mut *(addr as *mut PageManager) }
}

// ---- Self-tests ---------------------------------------------------------------


fn run_self_tests(fa: *mut FrameAlloc, pm: &mut PageManager) {
    kprintln!("--- self tests ---");

    // T1: frame alloc/free round-trip.
    let f1 = unsafe { (*fa).alloc_frame() }.unwrap_or_else(|| test::fail("T1 alloc_frame"));
    let f2 = unsafe { (*fa).alloc_frame() }.unwrap_or_else(|| test::fail("T1 alloc_frame 2"));
    test::check(f1 != f2, "T1 duplicate frame");
    unsafe { (*fa).free_frame(f1) };
    let f3 = unsafe { (*fa).alloc_frame() }.unwrap_or_else(|| test::fail("T1 realloc"));
    test::check(f3 == f1, "T1 free+alloc did not return freed frame");
    unsafe { (*fa).free_frame(f2) };
    unsafe { (*fa).free_frame(f3) };
    kprintln!("T1 frame alloc/free: PASS");

    // T2: map/unmap/translate round-trip at 2 GiB (outside the identity map).
    let vaddr = 0x8000_0000u64;
    let pa = unsafe { (*fa).alloc_frame() }.unwrap_or_else(|| test::fail("T2 frame for map"));
    kprintln!("T2: frame={:#x}", pa);
    pm.map_page(vaddr, pa, PFlags::PRESENT | PFlags::WRITABLE | PFlags::NO_EXEC)
        .unwrap_or_else(|| test::fail("T2 map_page"));
    kprintln!("T2: mapped");
    test::check(pm.translate(vaddr) == Some(pa), "T2 translate mismatch");
    kprintln!("T2: translate ok, dumping walk...");
    unsafe {
        let cur_cr3 = { let v: u64; core::arch::asm!("mov {}, cr3", out(reg) v, options(nostack)); v & 0x000F_FFFF_FFFF_F000 };
        kprintln!("  cr3={:#x}", cur_cr3);
        let mut table = crate::paging::PageTable::at(cur_cr3);
        for level in 0..3 {
            let i = crate::paging::index_for(vaddr, level);
            let e = table.entry(i);
            kprintln!("  L{}[{}] = {:#x}", level, i, e);
            table = crate::paging::PageTable::at(e & 0x000F_FFFF_FFFF_F000);
        }
        let e = table.entry(crate::paging::index_for(vaddr, 3));
        kprintln!("  PT[{}] = {:#x}", crate::paging::index_for(vaddr, 3), e);
    }
    kprintln!("T2: flushing TLB (CR3 reload)...");
    unsafe {
        let cr3: u64;
        core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
        core::arch::asm!("mov cr3, {}", in(reg) cr3, options(nostack));
    }
    kprintln!("T2: writing...");
    unsafe {
        let p = vaddr as *mut u64;
        core::ptr::write_volatile(p, 0xDEAD_BEEF_CAFE_1234);
        test::check(
            core::ptr::read_volatile(p) == 0xDEAD_BEEF_CAFE_1234,
            "T2 write through mapping",
        );
    }
    pm.unmap_page(vaddr);
    test::check(pm.translate(vaddr).is_none(), "T2 unmap not reflected");
    unsafe { (*fa).free_frame(pa) };
    kprintln!("T2 map/unmap/translate: PASS");

    // T3: heap — Box, Vec growth, String/format.
    let b = Box::new(42u64);
    test::check(*b == 42, "T3 Box");
    let mut v: Vec<u64> = Vec::new();
    for i in 0..10_000u64 {
        v.push(i.wrapping_mul(2654435761));
    }
    test::check(v.len() == 10_000, "T3 Vec length");
    test::check(v[9999] == 9999u64.wrapping_mul(2654435761), "T3 Vec content");
    drop(v);
    let s: String = format!("arx-heap-ok {}", 1234);
    test::check(s.contains("1234"), "T3 heap string format");
    drop(s);
    kprintln!("T3 heap Box/Vec/String: PASS");

    // T4: heap stress — xorshift churn of random alloc/free.
    let mut live: Vec<(usize, Box<[u8]>)> = Vec::new();
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    for round in 0..2000u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let size = (seed % 4096) as usize + 1;
        if seed & 1 == 0 || live.is_empty() {
            live.push((size, alloc::vec![0u8; size].into_boxed_slice()));
        } else {
            let idx = (seed as usize) % live.len();
            let (sz, _) = live.swap_remove(idx);
            test::check(sz > 0, "T4 zero-size block");
        }
        if round % 500 == 0 {
            let (used, allocs, frees) = heap::KERNEL_HEAP.stats();
            kprintln!("  T4 round {}: used={} allocs={} frees={}", round, used, allocs, frees);
        }
    }
    drop(live);
    kprintln!("T4 heap stress churn: PASS");

    // T5: leak check — after drops, heap usage must be bounded.
    let (used, allocs, frees) = heap::KERNEL_HEAP.stats();
    kprintln!("T5 heap after drops: used={} allocs={} frees={}", used, allocs, frees);
    test::check(used < 1024 * 1024, "T5 heap did not return memory (leak?)");

    // T6: IDT works — divide by zero lands in the handler, not a triple fault.
    // EXC_TEST_PENDING makes the handler finish the suite (it cannot return
    // through the naked stub, so it resumes via run_self_tests_resume).
    kprintln!("T6 triggering #DE — expect exception dump next");
    idt::EXC_TEST_PENDING.store(true, core::sync::atomic::Ordering::SeqCst);
    unsafe {
        core::arch::asm!(
            "xor edx, edx",
            "xor eax, eax",
            "div ecx",          // 0/0 -> #DE
            in("ecx") 0u32,
            options(nomem, nostack)
        );
    }
    // Unreachable if the IDT is right: the handler halts.
    test::fail("T6 #DE was not caught by the IDT");
}

/// Called by the exception handler when T6's intentional fault fires: the
/// naked stub cannot return, so the suite finishes from this fresh frame.
/// T6 passed; the suite continues with T7 (scheduler) from this clean frame.
pub fn run_self_tests_resume() -> ! {
    // NOTE: T9 (multi-CPU) runs inside T8's tail via preempt_test::run();
    // it asserts CPUS_ONLINE >= 2.
    kprintln!("T6 (resume path) continuing to T7");

    // T7: scheduler — spawn 3 tasks, run round-robin until all finish,
    // verify every task actually ran (counter > 0 per task).
    static COUNTERS: [core::sync::atomic::AtomicU64; 3] = [
        core::sync::atomic::AtomicU64::new(0),
        core::sync::atomic::AtomicU64::new(0),
        core::sync::atomic::AtomicU64::new(0),
    ];
    fn worker(idx: usize) {
        for _ in 0..100 {
            COUNTERS[idx].fetch_add(1, core::sync::atomic::Ordering::SeqCst);
            crate::sched::sched_yield();
        }
    }
    extern "C" fn w0() { worker(0) }
    extern "C" fn w1() { worker(1) }
    extern "C" fn w2() { worker(2) }

    sched::spawn(w0);
    sched::spawn(w1);
    sched::spawn(w2);
    // The driver loop itself runs as a 4th task so every sched_yield happens
    // in task context (boot switches once, then never again).
    sched::spawn(driver);
    // Hand control to the scheduler forever: boot never returns from here.
    sched::sched_start();

    extern "C" fn driver() {
        for _ in 0..10_000 {
            let done = COUNTERS.iter().all(|c| c.load(core::sync::atomic::Ordering::SeqCst) >= 100);
            if done {
                break;
            }
            crate::sched::sched_yield();
        }
        let c: Vec<u64> = COUNTERS.iter().map(|c| c.load(core::sync::atomic::Ordering::SeqCst)).collect();
        crate::kprintln!("T7 task counters: {:?}", c);
        crate::test::check(c[0] >= 100 && c[1] >= 100 && c[2] >= 100, "T7 a task starved/lost");
        crate::kprintln!("T7 round-robin scheduler: PASS");

        // T8: true preemption — two spinners that never yield. They can only
        // make progress if the timer ISR force-switches between them.
        crate::preempt_test::run();
    }
}

// ---- Panic handler ------------------------------------------------------------

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    crate::serial::force_unlock();
    kprintln!("\nKERNEL PANIC: {}", info);
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}
