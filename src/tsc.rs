//! TSC frequency calibration (measured against the 1.193 MHz PIT) and
//! cycle counting for the IPC benchmark.

use core::sync::atomic::{AtomicU64, Ordering};

static HZ: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn read() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        core::arch::asm!("rdtsc", out("eax") lo, out("edx") hi, options(nostack));
    }
    (u64::from(hi) << 32) | u64::from(lo)
}

pub fn hz() -> u64 {
    let h = HZ.load(Ordering::Relaxed);
    if h != 0 {
        return h;
    }
    let h = calibrate();
    HZ.store(h, Ordering::Relaxed);
    h
}

/// Measure TSC ticks over one ~50 ms PIT interval. Safe here: called from the
/// BSP after the timer test, with interrupts off and no concurrent PIT user.
fn calibrate() -> u64 {
    const PIT_HZ: u32 = 1_193_182;
    const PORT_61: u16 = 0x61;
    unsafe {
        crate::serial::outb(0x43, 0xB0); // channel 2, lo/hi, mode 0
        let target = (PIT_HZ / 20) as u16;
        crate::serial::outb(0x42, target as u8);
        crate::serial::outb(0x42, (target >> 8) as u8);
        let gate = crate::serial::inb(PORT_61);
        crate::serial::outb(PORT_61, (gate & !0x02) | 0x01);
        let start = read();
        loop {
            if crate::serial::inb(PORT_61) & 0x20 != 0 {
                break;
            }
        }
        let ticks = read().wrapping_sub(start);
        crate::serial::outb(PORT_61, gate);
        ticks.saturating_mul(20)
    }
}
