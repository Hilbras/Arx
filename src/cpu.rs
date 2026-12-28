//! CPU hardening: enable SMEP and SMAP when supported, and provide the
//! AC-flag helpers needed to touch user memory with SMAP enabled.

use core::sync::atomic::{AtomicBool, Ordering};

static SMAP: AtomicBool = AtomicBool::new(false);

const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;
const CPUID_SMEP: u32 = 1 << 7;
const CPUID_SMAP: u32 = 1 << 20;

/// Enable SMEP/SMAP if the CPU advertises them. Safe to call once per boot.
pub fn init() {
    let leaf = unsafe { core::arch::x86_64::__cpuid(7) };
    let mut cr4: u64;
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nostack));
    }
    let mut next = cr4;
    if leaf.ebx & CPUID_SMEP != 0 {
        next |= CR4_SMEP;
    }
    if leaf.ebx & CPUID_SMAP != 0 {
        next |= CR4_SMAP;
        SMAP.store(true, Ordering::SeqCst);
    }
    if next != cr4 {
        unsafe {
            core::arch::asm!("mov cr4, {}", in(reg) next, options(nostack));
        }
    }
}

pub fn smap_enabled() -> bool {
    SMAP.load(Ordering::Relaxed)
}

/// Set AC so supervisor code may access user pages (no-op if SMAP is off).
#[inline]
pub unsafe fn stac() {
    if smap_enabled() {
        core::arch::asm!("stac", options(nostack));
    }
}

/// Clear AC after user-memory access.
#[inline]
pub unsafe fn clac() {
    if smap_enabled() {
        core::arch::asm!("clac", options(nostack));
    }
}
