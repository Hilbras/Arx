//! Kernel heap: first-fit free-list allocator with boundary tags.
//!
//! Block geometry (offsets from region base, all sizes multiples of 16):
//!   header (16 B): [size_with_flag][next_offset]   at block start
//!   footer (8 B):  [size_with_flag]                at block end - 8
//! `size_with_flag` = block size | FREE_FLAG (bit 0) for free blocks.
//! The free list is a LIFO singly-linked list over free blocks via `next`
//! (offsets from base; FREE_END terminates; allocated blocks are not in it).
//! `dealloc` merges with free neighbors in O(1): next via the header flag at
//! block_end, prev via the footer flag at block_start-8; absorbed blocks are
//! unlinked from the list. Allocations stamp a back-pointer (block offset)
//! at payload-8 so `dealloc` can find the block regardless of alignment.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

const HDR: usize = 16;
const FTR: usize = 8;
const MIN_BLOCK: usize = 32; // header + footer + 8 bytes payload
const FREE_FLAG: usize = 1;
const FREE_END: usize = usize::MAX;

pub struct KernelHeap {
    pub(crate) state: UnsafeCell<HeapState>,
    lock: AtomicUsize,
}

pub(crate) struct HeapState {
    pub(crate) base: *mut u8,
    pub(crate) size: usize,
    pub(crate) free_head: usize,
    pub(crate) used: usize,
    pub(crate) allocs: usize,
    pub(crate) frees: usize,
}

unsafe impl Sync for KernelHeap {}

pub const HEAP_SIZE: usize = 16 * 1024 * 1024;

impl KernelHeap {
    pub const fn empty() -> KernelHeap {
        KernelHeap {
            state: UnsafeCell::new(HeapState {
                base: ptr::null_mut(),
                size: 0,
                free_head: FREE_END,
                used: 0,
                allocs: 0,
                frees: 0,
            }),
            lock: AtomicUsize::new(0),
        }
    }

    /// Safety: `[base, base+size)` mapped writable, 16-aligned, heap-exclusive.
    pub unsafe fn init(&self, base: *mut u8, size: usize) {
        let st = &mut *self.state.get();
        st.base = base;
        st.size = size & !15;
        st.used = 0;
        st.allocs = 0;
        st.frees = 0;
        st.free_head = FREE_END;
        if st.size >= MIN_BLOCK {
            push_free(st, 0, st.size);
        }
    }

    pub fn stats(&self) -> (usize, usize, usize) {
        let saved = self.acquire();
        let st = unsafe { &*self.state.get() };
        let result = (st.used, st.allocs, st.frees);
        self.release(saved);
        result
    }

    fn acquire(&self) -> bool {
        let f: u64;
        unsafe { core::arch::asm!("pushfq; pop {}", out(reg) f, options(nomem, nostack, preserves_flags)) };
        let saved = f & (1 << 9) != 0;
        unsafe { core::arch::asm!("cli", options(nomem, nostack, preserves_flags)) };
        while self.lock.swap(1, Ordering::Acquire) != 0 {
            core::hint::spin_loop();
        }
        saved
    }

    fn release(&self, saved_if: bool) {
        self.lock.store(0, Ordering::Release);
        if saved_if {
            unsafe { core::arch::asm!("sti", options(nomem, nostack, preserves_flags)) };
        }
    }
}

/// Write free-block header+footer and prepend to the free list.
unsafe fn push_free(st: &mut HeapState, off: usize, size: usize) {
    let h = st.base.add(off) as *mut usize;
    *h = size | FREE_FLAG;
    *h.add(1) = st.free_head;
    *(st.base.add(off + size - FTR) as *mut usize) = size | FREE_FLAG;
    st.free_head = off;
}

/// Unlink `off` from the free list (must be present). O(list length).
unsafe fn unlink(st: &mut HeapState, off: usize) {
    let mut prev: usize = usize::MAX;
    let mut node = st.free_head;
    while node != FREE_END {
        let next = *(st.base.add(node).add(8) as *mut usize);
        if node == off {
            if prev == usize::MAX {
                st.free_head = next;
            } else {
                *(st.base.add(prev).add(8) as *mut usize) = next;
            }
            return;
        }
        prev = node;
        node = next;
    }
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let saved = self.acquire();
        let st = &mut *self.state.get();
        let need = layout.size().max(1);
        let align = layout.align().max(16);

        let mut prev: usize = usize::MAX;
        let mut cur = st.free_head;
        while cur != FREE_END {
            let hdr = st.base.add(cur) as *mut usize;
            let bsize = *hdr & !FREE_FLAG;
            let bnext = *hdr.add(1);

            // Coherent geometry or refuse (no rampage on corruption).
            if (bsize & 15) != 0
                || bsize < MIN_BLOCK
                || cur + bsize > st.size
                || (bnext != FREE_END && (bnext & 15) != 0)
            {
                self.release(saved);
                return ptr::null_mut();
            }

            let payload = (cur + HDR + align - 1) & !(align - 1);
            let pad = payload - (cur + HDR);
            // Block must cover header + pad + payload + footer.
            let asize = ((HDR + pad + need + FTR + 15) & !15).max(MIN_BLOCK);

            if asize <= bsize {
                // Take cur out of the list (we own it now).
                if prev == usize::MAX {
                    st.free_head = bnext;
                } else {
                    *(st.base.add(prev).add(8) as *mut usize) = bnext;
                }

                // Carve a tail free block if the remainder is worth keeping.
                let mut used_size = bsize;
                let tail_size = bsize - asize;
                if tail_size >= MIN_BLOCK {
                    let tail = cur + asize;
                    // Push tail onto the list (head insert; LIFO is fine).
                    let th = st.base.add(tail) as *mut usize;
                    *th = tail_size | FREE_FLAG;
                    *th.add(1) = st.free_head;
                    *(st.base.add(tail + tail_size - FTR) as *mut usize) = tail_size | FREE_FLAG;
                    st.free_head = tail;
                    used_size = asize;
                }

                // Stamp the allocation: real size in header+footer, back-pointer.
                let h = st.base.add(cur) as *mut usize;
                *h = used_size;
                *(st.base.add(payload - 8) as *mut usize) = cur;
                *(st.base.add(cur + used_size - FTR) as *mut usize) = used_size;

                st.used += need;
                st.allocs += 1;
                self.release(saved);
                return st.base.add(payload);
            }
            prev = cur;
            cur = bnext;
        }
        self.release(saved);
        ptr::null_mut()
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let saved = self.acquire();
        let st = &mut *self.state.get();
        let payload = ptr as usize;

        // Back-pointer stamped by alloc: block offset at payload-8.
        let cur = *(payload as *const usize).sub(1);
        if cur == FREE_END
            || cur & 15 != 0
            || cur + MIN_BLOCK > st.size
        {
            self.release(saved);
            return; // corruption: refuse
        }
        let hdr = st.base.add(cur) as *mut usize;
        let size = *hdr;
        if (size & FREE_FLAG) != 0 || (size & 15) != 0 || size < MIN_BLOCK || cur + size > st.size {
            self.release(saved);
            return; // double free / corruption
        }

        let mut start = cur;
        let mut merged = size;

        // Merge NEXT if free: header flag at cur+size.
        if cur + size < st.size {
            let nh = st.base.add(cur + size) as *mut usize;
            let nraw = *nh;
            if nraw & FREE_FLAG != 0 {
                let nsz = nraw & !FREE_FLAG;
                if cur + size + nsz <= st.size {
                    unlink(st, cur + size);
                    merged += nsz;
                }
            }
        }

        // Merge PREV if free: footer flag at cur-8.
        if cur >= MIN_BLOCK {
            let praw = *(st.base.add(cur - FTR) as *mut usize);
            if praw & FREE_FLAG != 0 {
                let psz = praw & !FREE_FLAG;
                let pstart = cur - psz;
                if (psz & 15) == 0 && psz >= MIN_BLOCK && pstart + psz == cur {
                    unlink(st, pstart);
                    start = pstart;
                    merged += psz;
                }
            }
        }

        push_free(st, start, merged);
        st.used -= layout.size();
        st.frees += 1;
        self.release(saved);
    }
}

#[global_allocator]
pub static KERNEL_HEAP: KernelHeap = KernelHeap::empty();
