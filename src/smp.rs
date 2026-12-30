//! SMP: AP bring-up + per-CPU structures.
//!
//! Bring-up sequence per AP (standard INIT-SIPI-SIPI protocol):
//!   1. The linker loads the 16/32/64-bit trampoline at physical 0x8000
//!      (SIPI vector 8) as its own PT_LOAD segment.
//!   2. Fill the control block at 0x5000 (stack, entry, GS base, PML4, magic).
//!   3. Send targeted INIT → 10ms wait → SIPI(vector 8) → 200us →
//!      SIPI again if the "entered" flag didn't set.
//!   4. AP lands in ap_main with its own stack + GS base, increments the
//!      online-cpu counter, then halts. It does not touch the BSP's scheduler.
//!
//! Per-CPU: a small struct (cpu id, tick count) addressed via GS_BASE; M4's
//! runqueues hang off it in a later step.

use core::arch::asm;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

const TRAMPOLINE_PADDR: u64 = 0x8000; // SIPI vector 8 << 12

extern "C" {
    static ap_trampoline_bin: u8;
    static ap_trampoline_bin_end: u8;
    static gdt64_start: u8;
    static gdt64_end: u8;
}

/// Load the kernel's own GDT on this CPU. The AP comes up on the trampoline's
/// GDT, whose selector 0x08 is a 32-bit code segment; the kernel IDT gates
/// (selector 0x08) must resolve to the kernel's 64-bit code segment.
pub unsafe fn load_kernel_gdt() {
    let start = core::ptr::addr_of!(gdt64_start) as u64;
    let end = core::ptr::addr_of!(gdt64_end) as u64;
    let limit = (end - start - 1) as u16;
    asm!(
        "sub rsp, 10",
        "mov [rsp], {limit:r}",
        "mov [rsp+2], {base}",
        "lgdt [rsp]",
        "add rsp, 10",
        limit = in(reg) u64::from(limit),
        base = in(reg) start,
        options(nostack)
    );
}

/// Read IA32_GS_BASE (per-CPU struct pointer). MSR access, not rdgsbase:
/// CR4.FSGSBASE is not enabled.
pub fn gs_base() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") 0xC000_0101u32,
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    (u64::from(hi) << 32) | u64::from(lo)
}

pub fn this_cpu() -> *const PerCpu {
    gs_base() as *const PerCpu
}
const BLOCK_PADDR: u64 = 0x5000;
const AP_MAGIC: u64 = 0x4F47_5041;

// Control-block field offsets (mirror ap_trampoline.s).
const OFF_MAGIC: usize = 0x00;
const OFF_STACK: usize = 0x08;
const OFF_ENTRY: usize = 0x10;
const OFF_GS: usize = 0x18;
const OFF_PML4: usize = 0x20;
const OFF_DONE: usize = 0x28;

#[repr(C, align(64))]
pub struct PerCpu {
    pub cpu_id: u32,
    pub ticks: u64,
    /// This CPU's LAPIC mapping (virtual address).
    pub lapic: u64,
    /// Top of the current task's kernel stack (updated on every task switch).
    pub kernel_rsp: u64,
    /// Scratch slot used only during syscall entry to preserve user RSP before
    /// switching stacks; never shared across a context switch (IF=0 on entry).
    pub scratch_rsp: u64,
    /// SlotId of the task currently running on this CPU (0 = none).
    pub current_task: u64,
    /// True while this CPU is inside a scheduler-critical section.
    pub in_sched: u8,
}

pub const OFF_KERNEL_RSP: usize = core::mem::offset_of!(PerCpu, kernel_rsp);
pub const OFF_SCRATCH_RSP: usize = core::mem::offset_of!(PerCpu, scratch_rsp);

/// Install the BSP's per-CPU struct and set GS_BASE for syscall handling.
pub unsafe fn init_bsp() {
    let p = alloc_percpu(0);
    asm!(
        "mov rcx, 0xC0000101",
        "wrmsr",
        in("rax") p & 0xFFFF_FFFF,
        in("rdx") p >> 32,
        options(nostack)
    );
}

pub unsafe fn set_kernel_rsp(rsp: u64) {
    let p = this_cpu() as *mut PerCpu;
    (*p).kernel_rsp = rsp;
}

/// CPU index of the calling CPU (0 if GS is not initialized yet).
pub fn cpu_id() -> u32 {
    let b = gs_base();
    if b == 0 {
        0
    } else {
        unsafe { (*(b as *const PerCpu)).cpu_id }
    }
}

pub fn set_current_task(id: u64) {
    unsafe {
        let p = this_cpu() as *mut PerCpu;
        (*p).current_task = id;
    }
}

pub fn current_task() -> u64 {
    unsafe { (*this_cpu()).current_task }
}

pub fn set_in_sched(v: bool) {
    unsafe {
        let p = this_cpu() as *mut PerCpu;
        (*p).in_sched = v as u8;
    }
}

pub fn in_sched() -> bool {
    unsafe { (*this_cpu()).in_sched != 0 }
}

pub static CPUS_ONLINE: AtomicU32 = AtomicU32::new(1); // BSP counts itself

/// The BSP's PML4 (set at boot; APs reuse it).
pub static BSP_PML4: AtomicU32 = AtomicU32::new(0);

/// AP entry point (Rust). Called with interrupts disabled, own stack + GS.
/// Called from the trampoline with RDI = &PerCpu (also in GS_BASE).
extern "C" fn ap_main(_percpu: *const PerCpu) -> ! {
    CPUS_ONLINE.fetch_add(1, Ordering::SeqCst);

    // Switch from the trampoline GDT to the kernel GDT (0x08 = 64-bit code so
    // IDT gates resolve), load the shared IDT, and enable SMEP/SMAP on this CPU.
    unsafe {
        load_kernel_gdt();
        crate::idt::load();
    }
    crate::cpu::init();

    // Start this CPU's LAPIC timer with the BSP-calibrated interval. Vector 32
    // and LAPIC_FOR_IRQ were installed before AP bring-up; the shared IDT gate
    // and per-CPU LAPIC SIVR make the AP preemptible once it enables IF.
    let vaddr = crate::preempt::LAPIC_FOR_IRQ.load(Ordering::SeqCst);
    let tps = crate::lapic::CALIBRATED_TPS.load(Ordering::SeqCst);
    if vaddr != 0 && tps != 0 {
        let lapic = crate::lapic::Lapic::from_vaddr(vaddr);
        lapic.enable();
        let interval = ((tps / 50).max(1000).min(u32::MAX as u64)) as u32;
        lapic.timer_start_periodic(interval);
    }

    // Enter the per-CPU scheduler (idle task; tasks are placed on this CPU's
    // queue by spawn_any or stolen from another CPU).
    crate::sched::ap_start();
}

/// Bring up the AP with the given APIC id. Returns true if it reports online
/// within the timeout.
pub unsafe fn bring_up(apic_id: u8, lapic: &crate::lapic::Lapic, pml4_paddr: u64, _ticks_interval: u32) -> bool {
    // 1. Copy the trampoline to physical 0x8000 (SIPI vector 8). The section
    //    is linked with low VMA semantics; copying preserves its absolute refs.
    let src = &ap_trampoline_bin as *const u8;
    let src_len = (&ap_trampoline_bin_end as *const u8 as u64) - (src as u64);
    ptr::copy_nonoverlapping(src, TRAMPOLINE_PADDR as *mut u8, src_len as usize);
    crate::harden::set_page_rx(TRAMPOLINE_PADDR);

    // 2. Control block.
    // Per-CPU struct: give this AP id = apic_id; ticks counted per CPU.
    let percpu = alloc_percpu(apic_id as u64);
    let stack = alloc_ap_stack();
    let block = BLOCK_PADDR as *mut u64;
    ptr::write_volatile(block.add(OFF_MAGIC / 8), AP_MAGIC);
    ptr::write_volatile(block.add(OFF_STACK / 8), stack);
    ptr::write_volatile(block.add(OFF_ENTRY / 8), ap_main as *const () as u64);
    ptr::write_volatile(block.add(OFF_GS / 8), percpu);
    ptr::write_volatile(block.add(OFF_PML4 / 8), pml4_paddr);
    ptr::write_volatile(block.add(OFF_DONE / 8), 0);

    // 3. INIT-SIPI-SIPI.
    // Verify the control block content from the BSP side before INIT.
    let m0 = ptr::read_volatile(block.add(0));
    crate::kprintln!("smp: block magic readback = {:#x}", m0);
    lapic.send_init_to(apic_id);
    crate::lapic::wait_us(10_000); // 10 ms
    lapic.send_sipi_to(apic_id, 0x08);
    crate::lapic::wait_us(200);
    if ptr::read_volatile(block.add(OFF_DONE / 8)) == 0 {
        lapic.send_sipi_to(apic_id, 0x08);
        crate::lapic::wait_us(200);
    }
    ptr::read_volatile(block.add(OFF_DONE / 8)) != 0
}

const PERCPU_POOL_START: u64 = 0x6000;
const PERCPU_POOL_END: u64 = 0x6f00;
const PERCPU_SLOT: u64 = core::mem::size_of::<PerCpu>() as u64;
const PERCPU_MAX: u64 = (PERCPU_POOL_END - PERCPU_POOL_START) / PERCPU_SLOT;

/// Per-CPU structs live in low memory (below the trampoline) — a small fixed
/// pool at 0x6000..0x6f00, one `size_of::<PerCpu>()`-byte slot per CPU.
pub unsafe fn alloc_percpu(id: u64) -> u64 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::SeqCst) as u64;
    if n >= PERCPU_MAX {
        crate::test::fail("too many CPUs for PerCpu pool");
    }
    let addr = PERCPU_POOL_START + n * PERCPU_SLOT;
    ptr::write_volatile(addr as *mut PerCpu, PerCpu {
        cpu_id: id as u32,
        ticks: 0,
        lapic: 0,
        kernel_rsp: 0,
        scratch_rsp: 0,
        current_task: 0,
        in_sched: 0,
    });
    addr
}

/// AP stacks: carve from a fixed low-memory pool is wrong (below 1 MiB is
/// busy); use the kernel heap — virtual address, mapped in the shared PML4.
unsafe fn alloc_ap_stack() -> u64 {
    // 16 KiB, 16-aligned. GlobalAlloc is IRQ-safe (atomic lock) and the BSP
    // is the only caller here.
    let layout = core::alloc::Layout::from_size_align(16 * 1024, 16).unwrap();
    let p = alloc::alloc::alloc(layout);
    (p as u64) + 16 * 1024
}
