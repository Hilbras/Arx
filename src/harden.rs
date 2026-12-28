//! Kernel image lockdown: split the boot identity huge pages covering the
//! kernel and apply section permissions — text RX, rodata R+NX, data/bss RW+NX.
//! Low memory below 1 MiB keeps its boot permissions (AP trampoline at 0x8000
//! must stay executable).

use crate::frame::FrameAlloc;
use crate::paging::{index_for, PageManager, PageTable, PFlags};

const HUGE_2M: u64 = 0x20_0000;
const BASE_2M_MASK: u64 = 0x000F_FFFF_FFE0_0000;
const LOW_FLAGS: u64 = 0xFFF; // present..global bits in a PTE (no NX)

extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __data_end: u8;
    static __bss_start: u8;
    static __bss_end: u8;
}

fn addr_of(s: *const u8) -> u64 {
    s as u64
}

fn page_flags(va: u64, text: (u64, u64), ro: (u64, u64), rw: (u64, u64)) -> PFlags {
    let end = va + 4096;
    if va < text.1 && end > text.0 {
        PFlags::PRESENT
    } else if va < ro.1 && end > ro.0 {
        PFlags::PRESENT.union(PFlags::NO_EXEC)
    } else if (va < rw.1 && end > rw.0) || va >= 0x10_0000 {
        PFlags::PRESENT
            .union(PFlags::WRITABLE)
            .union(PFlags::NO_EXEC)
    } else {
        // Low 1 MiB: data-only (RW + NX). The AP trampoline page at 0x8000 is
        // temporarily writable here and switched to RX after the copy in
        // smp::bring_up via set_page_rx().
        PFlags::PRESENT
            .union(PFlags::WRITABLE)
            .union(PFlags::NO_EXEC)
    }
}

/// Split the 2 MiB huge pages that cover the kernel image and set per-section
/// permissions. Runs once on the BSP after the new PML4 is active.
pub unsafe fn lock_image(pm: &PageManager, frames: *mut FrameAlloc) {
    let text = (addr_of(&__text_start), addr_of(&__text_end));
    let ro = (addr_of(&__rodata_start), addr_of(&__rodata_end));
    let data = (addr_of(&__data_start), addr_of(&__data_end));
    let bss = (addr_of(&__bss_start), addr_of(&__bss_end));
    let rw = (data.0.min(bss.0), data.1.max(bss.1));

    let pml4 = PageTable::at(pm.pml4_paddr);
    let pdpt = PageTable::at(pml4.entry(index_for(0, 0)) & 0x000F_FFFF_FFFF_F000);
    let pd = PageTable::at(pdpt.entry(index_for(0, 1)) & 0x000F_FFFF_FFFF_F000);

    let chunks = ((bss.1 + HUGE_2M - 1) / HUGE_2M).max(1);
    for j in 0..chunks as usize {
        let e = pd.entry(j);
        if e & PFlags::PRESENT.bits() == 0 || e & PFlags::HUGE.bits() == 0 {
            continue;
        }
        let base = e & BASE_2M_MASK;
        let pt_frame = (*frames)
            .alloc_frame()
            .unwrap_or_else(|| crate::test::fail("harden: OOM splitting kernel mapping"));
        let pt = PageTable::at(pt_frame);
        pt.zero();
        for k in 0..512usize {
            let va = j as u64 * HUGE_2M + k as u64 * 4096;
            let pa = base + k as u64 * 4096;
            let flags = page_flags(va, text, ro, rw);
            pt.set_entry(k, pa | flags.bits());
        }
        let parent = (e & LOW_FLAGS & !PFlags::HUGE.bits()) | (e & PFlags::NO_EXEC.bits());
        pd.set_entry(j, pt_frame | parent | PFlags::PRESENT.bits());
    }
    // Flush the whole TLB now that every PTE is final.
    core::arch::asm!("mov cr3, {}", in(reg) pm.pml4_paddr, options(nostack));
}

/// Switch an already-mapped identity page to RX (no write, executable).
/// Used for the AP trampoline page after it is copied and before SIPI.
pub unsafe fn set_page_rx(vaddr: u64) {
    let page = vaddr & !0xFFF;
    let pm = crate::page_manager();
    let pa = pm
        .translate(page)
        .unwrap_or_else(|| crate::test::fail("harden: set_page_rx unmapped")) as u64
        & 0x000F_FFFF_FFFF_F000;
    if pm.map_page(page, pa, PFlags::PRESENT).is_none() {
        crate::test::fail("harden: set_page_rx failed");
    }
}
