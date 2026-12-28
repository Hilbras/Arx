//! GDT + 64-bit TSS setup.
//!
//! Selector layout:
//!   0x00 null
//!   0x08 kernel code (64-bit)
//!   0x10 kernel data
//!   0x18 kernel code alias
//!   0x20 user data (DPL=3)
//!   0x28 user code (DPL=3, L=1)  — `sysret` CS
//!   0x30 16-byte TSS descriptor

use core::ptr;

const KERNEL_CODE: u64 = 0x00AF_9A00_0000_FFFF;
const KERNEL_DATA: u64 = 0x00CF_9200_0000_FFFF;
const USER_DATA: u64 = 0x00CF_F200_0000_FFFF; // DPL=3, data
const USER_CODE: u64 = 0x00AF_FA00_0000_FFFF; // DPL=3, L=1 code

const TSS_SELECTOR: u16 = 0x30;
const TSS_SIZE: usize = 104;

/// 64-bit TSS (SYSTEM clause, no I/O bitmap).
#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

static mut GDT: [u64; 8] = [0; 8];
static mut TSS: Tss = Tss {
    reserved0: 0,
    rsp0: 0,
    rsp1: 0,
    rsp2: 0,
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: TSS_SIZE as u16,
};

#[repr(C, packed)]
struct Gdtr {
    limit: u16,
    base: u64,
}

fn tss_descriptor(base: u64, limit: u16) -> (u64, u64) {
    let lo = (limit as u64 & 0xFFFF)
        | ((base & 0xFFFF) << 16)
        | (((base >> 16) & 0xFF) << 32)
        | (0x89u64 << 40) // present, DPL0, type 9 = available 64-bit TSS
        | ((((limit as u64) >> 16) & 0xF) << 48)
        | (((base >> 24) & 0xFF) << 56);
    let hi = base >> 32;
    (lo, hi)
}

/// Install the kernel GDT (same selectors as `boot.s`) plus a TSS, then load TR.
/// Must run on the BSP before any CPL=3 entry.
pub unsafe fn init() {
    let tss_addr = ptr::addr_of!(TSS) as u64;
    let (tss_lo, tss_hi) = tss_descriptor(tss_addr, (TSS_SIZE - 1) as u16);
    let gdt = [
        0,
        KERNEL_CODE,
        KERNEL_DATA,
        KERNEL_CODE,
        USER_DATA,
        USER_CODE,
        tss_lo,
        tss_hi,
    ];
    *ptr::addr_of_mut!(GDT) = gdt;

    let gdtr = Gdtr {
        limit: (core::mem::size_of::<[u64; 8]>() - 1) as u16,
        base: ptr::addr_of!(GDT) as u64,
    };
    core::arch::asm!(
        "lgdt [{gdtr}]",
        "ltr ax",
        gdtr = in(reg) &gdtr,
        in("ax") TSS_SELECTOR,
        options(nostack, preserves_flags, readonly)
    );
}

/// Set the TSS ring-0 stack pointer used for CPL=3 -> CPL=0 transitions.
pub unsafe fn set_rsp0(addr: u64) {
    let tss = ptr::addr_of_mut!(TSS);
    ptr::write_unaligned(ptr::addr_of_mut!((*tss).rsp0), addr);
}
