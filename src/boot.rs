//! PVH boot info (`hvm_start_info`) parsing.
//!
//! QEMU's PVH loader places an `hvm_start_info` struct in low memory and passes
//! its physical address in EBX. Layout below matches the canonical definition in
//! Xen's start_info.h (XEN_HVM_START_MAGIC_VALUE = 0x336ec578): 32-bit scalars
//! first, then 64-bit pointers with natural alignment. Version >= 1 carries the
//! memory map + RSDP pointer.

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HvmStartInfo {
    pub magic: u32,          // 0x336ec578
    pub version: u32,        // 1
    pub flags: u32,          // SIF_xxx
    pub nr_modules: u32,
    pub modlist_paddr: u64,
    pub cmdline_paddr: u64,
    pub rsdp_paddr: u64,     // ACPI RSDP — consumed at M4 for MADT/APIC
    pub memmap_paddr: u64,
    pub memmap_entries: u32,
    pub reserved: u32,
}

pub const HVM_MAGIC: u32 = 0x336ec578; // XEN_HVM_START_MAGIC_VALUE (PVH ABI)

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HvmModEntry {
    pub paddr: u64,
    pub size: u64,
    pub cmdline_paddr: u64,
    pub reserved: u64,
}

/// e820-compatible memory map entry (PVH ABI: 24 bytes, u32 type + pad).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HvmMemmapEntry {
    pub addr: u64,
    pub size: u64,
    /// 1 = usable RAM, 2 = reserved, 3 = ACPI reclaimable, 4 = ACPI NVS, 5 = bad
    pub typ: u32,
    pub reserved: u32,
}

pub const MEMMAP_USABLE: u32 = 1;

/// A validated snapshot of the memory map, copied out of loader memory.
/// The loader's table lives in low RAM we intend to hand out later, so the
/// kernel must own its copy before the frame allocator starts giving pages away.
#[derive(Clone, Copy)]
pub struct MemRegion {
    pub start: u64,
    pub end: u64, // exclusive
    pub typ: u32,
}

pub struct BootInfo {
    pub regions: [MemRegion; MAX_REGIONS],
    pub nr_regions: usize,
    pub cmdline_addr: Option<u64>,
    pub rsdp_addr: Option<u64>,
}

pub const MAX_REGIONS: usize = 128;

/// Safety: `paddr` must point at a real, readable `HvmStartInfo` (identity-mapped).
/// We validate the magic before trusting anything else, and cap the entry count
/// so a corrupt table can't walk us out of the copied buffer.
pub unsafe fn parse(paddr: u64) -> Option<BootInfo> {
    let info = paddr as *const HvmStartInfo;
    if core::ptr::read_volatile(info).magic != HVM_MAGIC {
        return None;
    }

    let mut bi = BootInfo {
        regions: [MemRegion { start: 0, end: 0, typ: 0 }; MAX_REGIONS],
        nr_regions: 0,
        cmdline_addr: None,
        rsdp_addr: None,
    };

    // Version >= 1: memmap_entries > 0 means the table exists.
    let entries = core::ptr::read_volatile(info).memmap_entries;
    if entries > 0 {
        let table = core::ptr::read_volatile(info).memmap_paddr;
        for i in 0..entries.min(MAX_REGIONS as u32) {
            let e = (table + i as u64 * core::mem::size_of::<HvmMemmapEntry>() as u64)
                as *const HvmMemmapEntry;
            let (start, size, typ) =
                (core::ptr::read_volatile(e).addr, core::ptr::read_volatile(e).size, core::ptr::read_volatile(e).typ);
            bi.regions[bi.nr_regions] = MemRegion {
                start,
                end: start.saturating_add(size),
                typ,
            };
            bi.nr_regions += 1;
        }
    }

    let cmdline = core::ptr::read_volatile(info).cmdline_paddr;
    if cmdline != 0 {
        bi.cmdline_addr = Some(cmdline);
    }
    let rsdp = core::ptr::read_volatile(info).rsdp_paddr;
    if rsdp != 0 {
        bi.rsdp_addr = Some(rsdp);
    }

    Some(bi)
}

impl BootInfo {
    /// Usable-RAM regions for the frame allocator.
    pub fn usable_regions(&self) -> impl Iterator<Item = &MemRegion> {
        self.regions[..self.nr_regions]
            .iter()
            .filter(|r| r.typ == MEMMAP_USABLE)
    }
}
