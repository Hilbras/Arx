//! x86_64 page-table manipulation in Rust.
//!
//! Boot (boot.s) identity-maps the low 1 GiB with 2 MiB huge pages using tables
//! in low memory. This module owns a *new* PML4 built in Rust: it keeps the
//! identity map (so the serial port and kernel code stay reachable) and adds
//! 4 KiB-granular mappings through `map_page`. We switch CR3 to it once, and all
//! later mapping goes through these structures.

use crate::frame::{FrameAlloc, FRAME_SIZE};

/// Page-table entry flags (x86_64 format). Plain constants — a dependency on
/// the `bitflags` crate isn't warranted for six bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PFlags(pub u64);

impl PFlags {
    pub const PRESENT: PFlags = PFlags(1 << 0);
    pub const WRITABLE: PFlags = PFlags(1 << 1);
    pub const USER: PFlags = PFlags(1 << 2);
    pub const NO_CACHE: PFlags = PFlags(1 << 4);
    pub const ACCESSED: PFlags = PFlags(1 << 5);
    pub const DIRTY: PFlags = PFlags(1 << 6);
    pub const HUGE: PFlags = PFlags(1 << 7); // PS bit: 2 MiB page at PD level
    pub const GLOBAL: PFlags = PFlags(1 << 8);
    pub const NO_EXEC: PFlags = PFlags(1 << 63);

    #[inline]
    pub const fn bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: PFlags) -> bool {
        self.0 & other.0 == other.0
    }

    /// Union of two flag sets.
    #[inline]
    pub const fn union(self, other: PFlags) -> PFlags {
        PFlags(self.0 | other.0)
    }

    /// `self | other` via `|` operator.
    #[inline]
    pub const fn or(self, other: PFlags) -> PFlags {
        PFlags(self.0 | other.0)
    }
}

impl core::ops::BitOr for PFlags {
    type Output = PFlags;
    #[inline]
    fn bitor(self, rhs: PFlags) -> PFlags {
        PFlags(self.0 | rhs.0)
    }
}

const ENTRIES_PER_TABLE: usize = 512;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

#[repr(C, align(4096))]
pub struct PageTable {
    entries: [u64; ENTRIES_PER_TABLE],
}

impl PageTable {
    /// Safety: `paddr` must be a zeroed, frame-aligned, exclusively-owned table.
    pub unsafe fn at(paddr: u64) -> &'static mut PageTable {
        &mut *(paddr as *mut PageTable)
    }

    pub fn zero(&mut self) {
        self.entries = [0; ENTRIES_PER_TABLE];
    }

    #[inline]
    pub fn entry(&self, i: usize) -> u64 {
        self.entries[i]
    }

    #[inline]
    pub fn set_entry(&mut self, i: usize, v: u64) {
        self.entries[i] = v;
    }
}

/// Index of `vaddr` at a level: 0 = PML4, 1 = PDPT, 2 = PD, 3 = PT.
#[inline]
pub fn index_for(vaddr: u64, level: usize) -> usize {
    ((vaddr >> (12 + 9 * (3 - level))) & 0x1FF) as usize
}

pub struct PageManager {
    pub pml4_paddr: u64,
    frames: *mut FrameAlloc, // raw pointer: manager borrows the allocator for its lifetime
}

// Single-owner per CPU for now; shared ownership arrives with the M4 spinlocks.
unsafe impl Send for PageManager {}

impl PageManager {
    /// Allocate a fresh PML4 and copy the boot identity map's PML4[0] entry
    /// (PDPT pointer) so the low 1 GiB stays mapped. All other kernel mappings
    /// go through `map_page` from here on.
    pub fn new(frames: *mut FrameAlloc) -> Option<PageManager> {
        unsafe {
            let pml4 = (*frames).alloc_frame()?;
            let pt = PageTable::at(pml4);
            pt.zero();

            // Boot tables live at fixed addresses written by boot.s; read the
            // current CR3-mapped PML4's slot 0 to inherit the identity map.
            let cur_cr3 = read_cr3() & 0x000F_FFFF_FFFF_F000;
            let cur = PageTable::at(cur_cr3);
            pt.set_entry(0, cur.entry(0)); // present+writable huge-page tree

            Some(PageManager { pml4_paddr: pml4, frames })
        }
    }

    /// Wrap an existing PML4 (used to map pages into a cloned user PML4).
    pub fn from_pml4(pml4_paddr: u64, frames: *mut FrameAlloc) -> PageManager {
        PageManager { pml4_paddr, frames }
    }

    fn clone_table(&self, src_paddr: u64) -> Option<u64> {
        unsafe {
            let new = (*self.frames).alloc_frame()?;
            let dst = PageTable::at(new);
            dst.zero();
            let src = PageTable::at(src_paddr);
            for i in 0..ENTRIES_PER_TABLE {
                dst.set_entry(i, src.entry(i));
            }
            Some(new)
        }
    }

    /// Clone the active PML4 for a user task and also clone the PML4[0] ->
    /// PDPT[0] -> PD[0] path, so splitting user mappings (e.g. at 0x400000)
    /// never mutates the kernel's shared page tables. Other kernel mappings
    /// stay shared and supervisor-only.
    pub fn clone_pml4_for_user(&self) -> Option<u64> {
        unsafe {
            let new_pml4 = (*self.frames).alloc_frame()?;
            let dst = PageTable::at(new_pml4);
            dst.zero();
            let src = PageTable::at(self.pml4_paddr);
            for i in 0..ENTRIES_PER_TABLE {
                dst.set_entry(i, src.entry(i));
            }
            let e0 = dst.entry(0);
            if e0 & PFlags::PRESENT.bits() != 0 {
                let pdpt_new = self.clone_table(e0 & ADDR_MASK)?;
                let pdpt_dst = PageTable::at(pdpt_new);
                let epd = pdpt_dst.entry(0);
                if epd & PFlags::PRESENT.bits() != 0 && epd & PFlags::HUGE.bits() == 0 {
                    let pd_new = self.clone_table(epd & ADDR_MASK)?;
                    let pd_flags = (epd & 0xFFF) | (epd & PFlags::NO_EXEC.bits());
                    pdpt_dst.set_entry(0, pd_new | pd_flags | PFlags::PRESENT.bits());
                }
                let pml4_flags = (e0 & 0xFFF) | (e0 & PFlags::NO_EXEC.bits());
                dst.set_entry(0, pdpt_new | pml4_flags | PFlags::PRESENT.bits());
            }
            Some(new_pml4)
        }
    }

    /// Map one 4 KiB page. Allocates intermediate tables as needed.
    /// Returns the previous entry if one existed (overwrites it).
    ///
    /// Handles huge pages found on the walk: a 2 MiB (PS=1) PD entry is split
    /// into a fresh 4 KiB PT so the new mapping can be inserted without
    /// corrupting the surrounding region (needed for LAPIC MMIO above 1 GiB
    /// and any 4 KiB mapping inside boot huge-page territory).
    ///
    /// Parent U/S updates affect the whole tree below them; the only user
    /// mappings come from `user_test::run`, which reloads CR3 after setup.
    /// `invlpg` at the end covers the requested leaf.
    pub fn map_page(&mut self, vaddr: u64, paddr: u64, flags: PFlags) -> Option<u64> {
        debug_assert!(vaddr % FRAME_SIZE == 0 && paddr % FRAME_SIZE == 0);
        unsafe {
            let pml4 = PageTable::at(self.pml4_paddr);
            let mut table = pml4;
            let user = flags.bits() & PFlags::USER.bits();
            for level in 0..3 {
                let i = index_for(vaddr, level);
                let e = table.entry(i);
                if e & PFlags::PRESENT.bits() == 0 {
                    let newf = (*self.frames).alloc_frame()?;
                    let t = PageTable::at(newf);
                    t.zero();
                    // NX on ANY parent blocks instruction fetch for all leaves
                    // below it. Only mark parents NX for kernel-only walks.
                    let parent_nx = if user != 0 { 0 } else { PFlags::NO_EXEC.bits() };
                    table.set_entry(i, newf | PFlags::PRESENT.bits() | PFlags::WRITABLE.bits() | parent_nx | user);
                } else if user != 0 && e & PFlags::USER.bits() == 0 {
                    // Boot identity entries lack U/S; a user leaf below them
                    // would still #PF until every parent is marked user.
                    table.set_entry(i, (e | PFlags::USER.bits()) & !PFlags::NO_EXEC.bits());
                    let e = table.entry(i);
                    if e & PFlags::HUGE.bits() == 0 {
                        let next_paddr = e & ADDR_MASK;
                        table = PageTable::at(next_paddr);
                        continue;
                    }
                }
                let e = table.entry(i);
                if e & PFlags::HUGE.bits() != 0 {
                    // Huge page in the way (PS=1 at PD=2 MiB): split into a
                    // fresh 4 KiB PT mirroring the 2 MiB region, then walk
                    // through it. (Level-1/PDPT huge pages don't exist in our
                    // boot map; if one appears, refuse.)
                    if level != 2 {
                        return None;
                    }
                    let newf = (*self.frames).alloc_frame()?;
                    let t = PageTable::at(newf);
                    t.zero();
                    let base = e & 0x000F_FFFF_FE00_0000u64;
                    // The walk above may have added U/S to the huge entry;
                    // untouched leaves must not inherit it. They stay kernel
                    // pages with NX; the requested leaf gets caller flags below.
                    let leaf_flags = e
                        & !(0x000F_FFFF_FE00_0000u64
                            | PFlags::HUGE.bits()
                            | PFlags::USER.bits()
                            | PFlags::NO_EXEC.bits());
                    let kernel_leaf = leaf_flags | PFlags::NO_EXEC.bits();
                    for k in 0..512u64 {
                        t.set_entry(k as usize, base + k * 0x1000 | kernel_leaf);
                    }
                    // Replace the huge entry with a pointer to the new table.
                    let parent_nx = if user != 0 { 0 } else { PFlags::NO_EXEC.bits() };
                    table.set_entry(
                        i,
                        newf
                            | (e & (PFlags::PRESENT.bits() | PFlags::WRITABLE.bits()))
                            | parent_nx
                            | user,
                    );
                }
                let next_paddr = table.entry(i) & ADDR_MASK;
                table = PageTable::at(next_paddr);
            }
            let i = index_for(vaddr, 3);
            let prev = table.entry(i);
            table.set_entry(i, paddr | flags.bits());
            // Invalidate the TLB entry for this page.
            invlpg(vaddr);
            Some(prev)
        }
    }

    pub fn unmap_page(&mut self, vaddr: u64) -> Option<u64> {
        unsafe {
            let mut table = PageTable::at(self.pml4_paddr);
            for level in 0..3 {
                let i = index_for(vaddr, level);
                let e = table.entry(i);
                if e & PFlags::PRESENT.bits() == 0 {
                    return None;
                }
                table = PageTable::at(e & ADDR_MASK);
            }
            let i = index_for(vaddr, 3);
            let prev = table.entry(i);
            table.set_entry(i, 0);
            invlpg(vaddr);
            Some(prev)
        }
    }

    /// Translate a virtual address to its physical address, if mapped.
    pub fn translate(&self, vaddr: u64) -> Option<u64> {
        unsafe {
            let mut table = PageTable::at(self.pml4_paddr);
            for level in 0..3 {
                let i = index_for(vaddr, level);
                let e = table.entry(i);
                if e & PFlags::PRESENT.bits() == 0 {
                    return None;
                }
                // Huge page at this level: compose from the entry directly.
                if e & PFlags::HUGE.bits() != 0 {
                    let base = e & (if level == 1 { 0x000F_FFFF_C000_0000 } else { 0x000F_FFFF_FFE0_0000 });
                    return Some(base | (vaddr & 0x1F_FFFF));
                }
                table = PageTable::at(e & ADDR_MASK);
            }
            let i = index_for(vaddr, 3);
            let e = table.entry(i);
            if e & PFlags::PRESENT.bits() == 0 {
                None
            } else {
                Some((e & ADDR_MASK) | (vaddr & 0xFFF))
            }
        }
    }

    /// Activate this page table.
    pub fn switch_to(&self) {
        unsafe {
            let cr3 = self.pml4_paddr;
            core::arch::asm!("mov cr3, {}", in(reg) cr3, options(nostack));
        }
    }

    /// Recursively clone a page-table tree (huge-page leaves are kept as-is).
    fn deep_clone_level(&self, src_paddr: u64, level: usize) -> Option<u64> {
        let new = self.clone_table(src_paddr)?;
        if level < 3 {
            unsafe {
                let dst = PageTable::at(new);
                for i in 0..ENTRIES_PER_TABLE {
                    let e = dst.entry(i);
                    if e & PFlags::PRESENT.bits() == 0 || e & PFlags::HUGE.bits() != 0 {
                        continue;
                    }
                    let child = self.deep_clone_level(e & ADDR_MASK, level + 1)?;
                    let flags = (e & 0xFFF) | (e & PFlags::NO_EXEC.bits());
                    dst.set_entry(i, child | flags | PFlags::PRESENT.bits());
                }
            }
        }
        Some(new)
    }

    /// Deep-clone the active PML4: every non-huge page-table level gets its
    /// own frame. Used by the block driver so page-table mutations in the
    /// driver's address space cannot affect the core (data frames stay shared).
    pub fn clone_current_pml4_deep(&self) -> Option<u64> {
        self.deep_clone_level(current_pml4(), 0)
    }

    /// Reclaim a user PML4 created by `clone_pml4_for_user`: frees the private
    /// PML4/PDPT/PD frames and the PT split for the user PD index. Shared
    /// lower tables and data frames are not touched.
    pub fn free_user_pml4(&self, pml4_paddr: u64, user_pd_index: usize) {
        unsafe {
            let pml4 = PageTable::at(pml4_paddr);
            let e0 = pml4.entry(0);
            if e0 & PFlags::PRESENT.bits() != 0 && e0 & PFlags::HUGE.bits() == 0 {
                let pdpt_pa = e0 & ADDR_MASK;
                let pdpt = PageTable::at(pdpt_pa);
                let epd = pdpt.entry(0);
                if epd & PFlags::PRESENT.bits() != 0 && epd & PFlags::HUGE.bits() == 0 {
                    let pd_pa = epd & ADDR_MASK;
                    let pd = PageTable::at(pd_pa);
                    let e = pd.entry(user_pd_index);
                    if e & PFlags::PRESENT.bits() != 0 && e & PFlags::HUGE.bits() == 0 {
                        (*self.frames).free_frame(e & ADDR_MASK);
                    }
                    (*self.frames).free_frame(pd_pa);
                }
                (*self.frames).free_frame(pdpt_pa);
            }
            (*self.frames).free_frame(pml4_paddr);
        }
    }

    /// Clone the currently active PML4 into a fresh frame. Lower page tables
    /// stay shared: this gives a task its own top-level address space while
    /// keeping kernel mappings (identity map, heap, MMIO) identical.
    pub fn clone_current_pml4(&self) -> Option<u64> {
        unsafe {
            let frame = (*self.frames).alloc_frame()?;
            let dst = PageTable::at(frame);
            dst.zero();
            let src = PageTable::at(current_pml4());
            for i in 0..ENTRIES_PER_TABLE {
                dst.set_entry(i, src.entry(i));
            }
            Some(frame)
        }
    }
}

/// Physical address of the active top-level page table.
pub fn current_pml4() -> u64 {
    read_cr3() & ADDR_MASK
}

#[inline]
fn read_cr3() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) v, options(nostack)) };
    v
}

#[inline]
fn invlpg(vaddr: u64) {
    unsafe {
        core::arch::asm!(
            "invlpg [{}]",
            in(reg) vaddr,
            options(nostack, preserves_flags)
        );
    }
}
