//! Minimal spinlock — no external crates. Lock is a single AtomicBool.
//! Guard derefs to &mut T via UnsafeCell.
//!
//! IRQ-safety: `lock()` saves RFLAGS.IF, disables interrupts, then spins.
//! Releasing restores IF. This makes the scheduler lock safe against the
//! timer ISR (which itself calls sched_yield): without it, a task holding
//! SCHED while the timer fires would deadlock on a re-entrant acquire.
//! Note: release restores the *caller's own* saved IF, which is correct
//! because lock/unlock are strictly paired within one task's flow.
//! (Nested locks use separate Mutex objects; each preserves its own IF.)

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

pub struct Mutex<T> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for Mutex<T> {}
unsafe impl<T: Send> Sync for Mutex<T> {}

pub struct Guard<'a, T> {
    m: &'a Mutex<T>,
    saved_if: bool,
}

#[inline]
fn flags_if_set() -> bool {
    let f: u64;
    unsafe { core::arch::asm!("pushfq; pop {}", out(reg) f, options(nomem, nostack, preserves_flags)) };
    f & (1 << 9) != 0
}

impl<T> Mutex<T> {
    pub const fn new(v: T) -> Mutex<T> {
        Mutex { locked: AtomicBool::new(false), data: UnsafeCell::new(v) }
    }

    pub fn lock(&self) -> Guard<'_, T> {
        let saved_if = flags_if_set();
        unsafe { core::arch::asm!("cli", options(nomem, nostack, preserves_flags)) };
        while self.locked.swap(true, Ordering::Acquire) {
            // Spin with interrupts off: whoever holds the lock can't be
            // preempted on this CPU, and the holder is on another flow
            // that will complete without our interrupts.
            core::hint::spin_loop();
        }
        Guard { m: self, saved_if }
    }

    /// Internal: release the raw lock bit (used by Guard::drop).
    fn unlock_raw(&self) {
        self.locked.store(false, Ordering::Release);
    }
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.m.data.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.m.data.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.m.unlock_raw();
        if self.saved_if {
            unsafe { core::arch::asm!("sti", options(nomem, nostack, preserves_flags)) };
        }
    }
}
