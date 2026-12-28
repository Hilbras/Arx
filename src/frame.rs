//! Physical frame allocator: bitmap over usable RAM, 4 KiB frames.
//!
//! M2 scope: the PVH memory map in QEMU is dominated by one big usable region
//! (the machine's RAM), so the first cut allocates from a single contiguous
//! span: the largest usable region, clipped to [max(region_start, kernel_end),
//! region_end). Reserved (never handed out): the kernel image, boot page
//! tables, the boot-info + memmap structures, and the bitmap itself.
//!
//! SMP/IRQ-safe: `alloc_frame`/`free_frame` use an internal lock that saves
//! and restores RFLAGS.IF.

use crate::boot::{BootInfo, MemRegion};

pub const FRAME_SIZE: u64 = 4096;
const BITS_PER_WORD: usize = 64;

pub struct FrameAlloc {
    bitmap: *mut u64,
    nwords: usize,
    base_paddr: u64, // physical address of frame 0
    nframes: usize,
    next_free: usize, // search hint
    used: usize,
    /// SMP safety: the AP and BSP both allocate through the shared raw
    /// pointer (M4). IRQ-safety is folded in: the lock saves/restores IF.
    lock: core::sync::atomic::AtomicBool,
}

// The bitmap lives in memory we control (kernel image .bss, or a reserved frame
// region) and only this allocator touches it; heap access comes later through
// the same &mut self discipline.
unsafe impl Send for FrameAlloc {}

impl FrameAlloc {
    /// Compute the allocation span from the boot memory map.
    /// Returns (base_paddr, nframes) for the chosen span.
    pub fn choose_span(bi: &BootInfo, kernel_end: u64, bitmap_bytes: usize) -> Option<(u64, usize)> {
        // Largest usable region wins.
        let best: Option<&MemRegion> = bi
            .usable_regions()
            .max_by_key(|r| r.end - r.start);
        let r = best?;
        // Start above the kernel image so we never hand out kernel pages.
        let start = ((r.start.max(kernel_end)) + FRAME_SIZE - 1) & !(FRAME_SIZE - 1);
        let end = r.end & !(FRAME_SIZE - 1);
        if start >= end {
            return None;
        }
        let total = ((end - start) / FRAME_SIZE) as usize;
        // Reserve room for the bitmap at the front of the span, and never
        // exceed what the bitmap bytes can index (1 bit per frame). Without
        // this cap >16 GiB RAM would write past the 512 KiB bitmap in .bss.
        let bitmap_frames = (bitmap_bytes + FRAME_SIZE as usize - 1) / FRAME_SIZE as usize;
        let max_frames = bitmap_bytes.saturating_mul(8);
        let nframes = total.saturating_sub(bitmap_frames).min(max_frames);
        if nframes == 0 {
            return None;
        }
        Some((start + (bitmap_frames as u64) * FRAME_SIZE, nframes))
    }

    /// Safety: `bitmap_buf` must be `nwords * 8` bytes of writable, zeroed memory
    /// that nothing else touches for the kernel's lifetime.
    pub unsafe fn init(bitmap_buf: *mut u64, nwords: usize, base_paddr: u64, nframes: usize) -> FrameAlloc {
        core::ptr::write_bytes(bitmap_buf, 0, nwords);
        FrameAlloc {
            bitmap: bitmap_buf,
            nwords,
            base_paddr,
            nframes,
            next_free: 0,
            used: 0,
            lock: core::sync::atomic::AtomicBool::new(false),
        }
    }

    fn acquire(&self) -> bool {
        // Save IF, disable interrupts, spin. Returns the saved IF state.
        let f: u64;
        unsafe { core::arch::asm!("pushfq; pop {}", out(reg) f, options(nomem, nostack, preserves_flags)) };
        let saved = f & (1 << 9) != 0;
        unsafe { core::arch::asm!("cli", options(nomem, nostack, preserves_flags)) };
        while self.lock.swap(true, core::sync::atomic::Ordering::Acquire) {
            core::hint::spin_loop();
        }
        saved
    }

    fn release(&self, saved_if: bool) {
        self.lock.store(false, core::sync::atomic::Ordering::Release);
        if saved_if {
            unsafe { core::arch::asm!("sti", options(nomem, nostack, preserves_flags)) };
        }
    }

    #[inline]
    fn idx_ok(&self, idx: usize) -> bool {
        idx < self.nframes
    }

    pub fn alloc_frame(&self) -> Option<u64> {
        let saved = self.acquire();
        let r = unsafe { (*(self as *const Self as *mut Self)).alloc_frame_inner() };
        self.release(saved);
        r
    }

    fn alloc_frame_inner(&mut self) -> Option<u64> {
        // First-fit from the hint; wraps once to catch freed low frames.
        for pass in 0..2 {
            let start = if pass == 0 { self.next_free } else { 0 };
            let end = if pass == 0 { self.nframes } else { self.next_free };
            for i in start..end {
                let (w, b) = (i / BITS_PER_WORD, i % BITS_PER_WORD);
                if w >= self.nwords {
                    break;
                }
                if unsafe { *self.bitmap.add(w) } & (1u64 << b) == 0 {
                    unsafe { *self.bitmap.add(w) |= 1u64 << b };
                    self.next_free = (i + 1).min(self.nframes);
                    self.used += 1;
                    return Some(self.base_paddr + (i as u64) * FRAME_SIZE);
                }
            }
        }
        None
    }

    pub fn free_frame(&self, paddr: u64) {
        let saved = self.acquire();
        unsafe { (*(self as *const Self as *mut Self)).free_frame_inner(paddr) };
        self.release(saved);
    }

    fn free_frame_inner(&mut self, paddr: u64) {
        if paddr < self.base_paddr || paddr % FRAME_SIZE != 0 {
            return;
        }
        let idx = ((paddr - self.base_paddr) / FRAME_SIZE) as usize;
        if !self.idx_ok(idx) {
            return;
        }
        let (w, b) = (idx / BITS_PER_WORD, idx % BITS_PER_WORD);
        if w >= self.nwords {
            return;
        }
        let bit = 1u64 << b;
        let word = unsafe { *self.bitmap.add(w) };
        if word & bit == 0 {
            return; // double free or never allocated
        }
        unsafe { *self.bitmap.add(w) = word & !bit };
        if idx < self.next_free {
            self.next_free = idx;
        }
        self.used -= 1;
    }

    pub fn frames_used(&self) -> usize {
        self.used
    }

    pub fn frames_total(&self) -> usize {
        self.nframes
    }
}
