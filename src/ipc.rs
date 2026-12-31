//! Shared-memory SPSC rings: the IPC primitive exposed through syscalls.
//!
//! One ring per direction. Producers only touch `head`, consumers only touch
//! `tail`; both use release/acquire so a filled slot is visible before the
//! index that publishes it. An IRQ-safe spinlock also serializes each whole
//! push/pop: the rings are global, so a timer preemption between an index load
//! and its store must not let another task observe a half-updated ring.

use crate::spin::Mutex;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, Default)]
pub struct Msg {
    pub seq: u64,
    pub payload: u64,
}

/// Producer index, cache-line padded away from the consumer index so the two
/// sides never false-share. `head` is written by the producer only.
#[repr(C, align(64))]
struct PaddedHead(AtomicUsize);

/// Consumer index, cache-line padded away from the producer index.
#[repr(C, align(64))]
struct PaddedTail(AtomicUsize);

pub struct Ring<const N: usize> {
    head: PaddedHead,
    tail: PaddedTail,
    slots: UnsafeCell<[Msg; N]>,
    lock: Mutex<()>,
}

// SPSC: head and tail are written by different sides; slot access is gated by
// the published indices and the lock.
unsafe impl<const N: usize> Sync for Ring<N> {}

impl<const N: usize> Ring<N> {
    pub const fn new() -> Self {
        Self {
            head: PaddedHead(AtomicUsize::new(0)),
            tail: PaddedTail(AtomicUsize::new(0)),
            slots: UnsafeCell::new([Msg { seq: 0, payload: 0 }; N]),
            lock: Mutex::new(()),
        }
    }

    pub fn push(&self, msg: Msg) -> bool {
        let _guard = self.lock.lock();
        let head = self.head.0.load(Ordering::Relaxed);
        let tail = self.tail.0.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= N {
            return false;
        }
        unsafe { (*self.slots.get())[head % N] = msg };
        self.head.0.store(head.wrapping_add(1), Ordering::Release);
        true
    }

    pub fn pop(&self) -> Option<Msg> {
        let _guard = self.lock.lock();
        let tail = self.tail.0.load(Ordering::Relaxed);
        let head = self.head.0.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let msg = unsafe { (*self.slots.get())[tail % N] };
        self.tail.0.store(tail.wrapping_add(1), Ordering::Release);
        Some(msg)
    }

    pub fn reset(&self) {
        let _guard = self.lock.lock();
        self.head.0.store(0, Ordering::SeqCst);
        self.tail.0.store(0, Ordering::SeqCst);
    }
}

/// Kernel -> user deliveries, and user -> kernel replies.
static TO_USER: Ring<64> = Ring::new();
static TO_KERNEL: Ring<64> = Ring::new();

pub fn send_to_user(msg: Msg) -> bool {
    TO_USER.push(msg)
}

pub fn recv_from_user() -> Option<Msg> {
    TO_USER.pop()
}

pub fn send_to_kernel(msg: Msg) -> bool {
    TO_KERNEL.push(msg)
}

pub fn recv_from_kernel() -> Option<Msg> {
    TO_KERNEL.pop()
}

/// T10: push/pop ping-pong across both rings, report measured ns/round-trip.
pub fn benchmark() {
    const ITERS: u64 = 20_000;
    TO_USER.reset();
    TO_KERNEL.reset();

    let start = crate::tsc::read();
    for i in 0..ITERS {
        if !send_to_user(Msg { seq: i, payload: i ^ 0x5A5A }) {
            crate::test::fail("T10 ring full on send");
        }
        let a = match recv_from_user() {
            Some(m) => m,
            None => crate::test::fail("T10 ring empty on recv"),
        };
        if a.seq != i || a.payload != (i ^ 0x5A5A) {
            crate::test::fail("T10 ring payload mismatch");
        }
        if !send_to_kernel(a) {
            crate::test::fail("T10 reply ring full");
        }
        let b = match recv_from_kernel() {
            Some(m) => m,
            None => crate::test::fail("T10 reply ring empty"),
        };
        if b.seq != i {
            crate::test::fail("T10 reply seq mismatch");
        }
    }
    let ticks = crate::tsc::read().wrapping_sub(start);
    let hz = crate::tsc::hz();
    let ns_per = (ticks as u128 * 1_000_000_000 / (hz as u128)) / ITERS as u128;
    crate::kprintln!(
        "T10 IPC ring: {} round-trips, {} TSC ticks @ {} Hz, {} ns/round-trip",
        ITERS, ticks, hz, ns_per
    );
    crate::test::check(ns_per < 100_000, "T10 IPC round-trip too slow");
    #[cfg(feature = "bench")]
    crate::kprintln!("BENCH arx ipc_ns={} iterations={}", ns_per, ITERS);
    crate::kprintln!("T10 shared-memory ring IPC: PASS");
}
