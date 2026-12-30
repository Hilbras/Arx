//! LAPIC detection + timer, and the PIT fallback calibration.
//!
//! The local APIC is at a fixed MMIO address (0xFEE00000 default, IA32_APIC_BASE
//! MSR may relocate it). We map it into the page manager's address space, enable
//! it, calibrate its tick frequency against the PIT, and program a periodic
//! timer that fires the scheduler-preempt interrupt (vector 32).

use core::arch::asm;
use crate::paging::{PageManager, PFlags};

pub const LAPIC_DEFAULT_BASE: u64 = 0xFEE0_0000;
const TIMER_VECTOR: u8 = 32;

// LAPIC register offsets (u32-sized, 128-bit aligned spacing)
const REG_ID: usize = 0x20;
const REG_EOI: usize = 0xB0;
const REG_SIVR: usize = 0xF0;
const REG_ICR: usize = 0x380;
const REG_DCR: usize = 0x3E0;
const REG_TIMER_ICR: usize = 0x380; // initial count (same offset as ICR: 0x380)
const REG_TIMER_INIT: usize = 0x380;
const REG_TIMER_CUR: usize = 0x390;
const REG_LVT_TIMER: usize = 0x320;

pub struct Lapic {
    base_vaddr: u64,
}

impl Lapic {
    /// Map `paddr` (read from MSR) into the kernel's page tables and enable.
    pub fn new(pm: &mut PageManager, paddr: u64) -> Option<Lapic> {
        // Map 2 pages (LAPIC MMIO is 4 KiB-aligned; a page is enough but two is
        // harmless) at a fixed virtual window above the heap.
        const LAPIC_VADDR: u64 = 0x1_0100_0000; // above identity map, past heap window
        let frame0 = paddr & !0xFFF;
        for i in 0..2u64 {
            pm.map_page(LAPIC_VADDR + i * 0x1000, frame0 + i * 0x1000,
                PFlags::PRESENT | PFlags::WRITABLE | PFlags::NO_CACHE | PFlags::NO_EXEC)?;
        }
        let lapic = Lapic { base_vaddr: LAPIC_VADDR };
        // Enable: spurious-interrupt vector register bit 8 (APIC enable), vector 0xFF.
        lapic.enable();
        Some(lapic)
    }

    /// Enable this CPU's local APIC (SIVR bit 8, spurious vector 0xFF).
    pub fn enable(&self) {
        self.write(REG_SIVR, 0x1FF);
    }

    /// Wrap an already-mapped LAPIC window (the vaddr saved in LAPIC_FOR_IRQ).
    /// Lets soak rearm the timer without remapping MMIO or replacing that global.
    pub fn from_vaddr(base_vaddr: u64) -> Lapic {
        Lapic { base_vaddr }
    }

    fn read(&self, reg: usize) -> u32 {
        unsafe { (self.base_vaddr as *const u32).add(reg / 4).read_volatile() }
    }

    fn write(&self, reg: usize, v: u32) {
        unsafe { (self.base_vaddr as *mut u32).add(reg / 4).write_volatile(v) }
    }

    pub fn id(&self) -> u32 {
        self.read(REG_ID) >> 24
    }

    pub fn base_vaddr(&self) -> u64 {
        self.base_vaddr
    }

    pub fn read_version(&self) -> u32 {
        self.read(0x30)
    }

    /// Program the timer: divisor 16, periodic mode, `ticks` per interrupt,
    /// vector 32 (masked-enable via LVT). interrupts must be enabled by caller.
    pub fn timer_start_periodic(&self, ticks: u32) {
        self.timer_start_periodic_vector(ticks, 32);
    }

    /// Same, with an explicit LVT vector (the AP uses 33 with its own ISR).
    pub fn timer_start_periodic_vector(&self, ticks: u32, vector: u8) {
        // Robust (re)arm sequence for QEMU TCG: mask LVT, set DCR + INIT,
        // then unmask LVT last. Masking first guarantees the timer cannot
        // fire with a stale/zero count, and the final unmask kick-starts it.
        self.write(REG_LVT_TIMER, 0x10000); // masked
        self.write(REG_DCR, 0xB); // divide by 16
        self.write(REG_TIMER_INIT, ticks);
        self.write(REG_LVT_TIMER, vector as u32 | (1 << 17)); // periodic, unmasked
    }

    pub fn timer_stop(&self) {
        self.write(REG_TIMER_INIT, 0);
        self.write(REG_LVT_TIMER, 0x10000); // masked
    }

    pub fn read_lvt(&self) -> u32 {
        self.read(REG_LVT_TIMER)
    }

    pub fn read_dcr(&self) -> u32 {
        self.read(REG_DCR)
    }

    pub fn read_cur(&self) -> u32 {
        self.read(REG_TIMER_CUR)
    }

    pub fn send_eoi(&self) {
        self.write(REG_EOI, 0);
    }

    /// ICR low dword write (xAPIC: 0x300). High dword (dest) at 0x310.
    pub fn write_raw(&self, offset: usize, v: u32) {
        self.write(offset, v);
    }

    /// Targeted INIT (physical dest mode) to one APIC id.
    pub fn send_init_to(&self, apic_id: u8) {
        let low = (5u32 << 8) | (1u32 << 14); // INIT, assert, edge
        self.write_raw(0x310, (apic_id as u32) << 24);
        self.write_raw(0x300, low);
    }

    /// Targeted SIPI to one APIC id.
    pub fn send_sipi_to(&self, apic_id: u8, vector: u8) {
        let low = (6u32 << 8) | (vector as u32); // startup + vector
        self.write_raw(0x310, (apic_id as u32) << 24);
        self.write_raw(0x300, low);
    }

    /// Busy-wait ~`us` microseconds via PIT channel 0 (best-effort granularity).
    pub fn wait_us_unused(us: u32) {
        // PIT at ~1.193 MHz: us*1.193 ticks. Keep it simple; QEMU granularity
        // is fine for the 10ms/200us INIT-SIPI spacing.
        let ticks = ((us as u64) * 1193 + 999) / 1000;
        unsafe {
            // Channel 0 one-shot: mode 0, lo/hi.
            asm!("out dx, al", in("dx") 0x43u16, in("al") 0x30u8, options(nomem, nostack));
            asm!("out dx, al", in("dx") 0x40u16, in("al") (ticks as u8), options(nomem, nostack));
            asm!("out dx, al", in("dx") 0x40u16, in("al") ((ticks >> 8) as u8), options(nomem, nostack));
            // Status: port 0x61 bit 5 doesn't apply to ch0; poll counter via
            // readback (latch count, read 0x40).
            loop {
                asm!("out dx, al", in("dx") 0x43u16, in("al") 0x00u8, options(nomem, nostack));
                let lo: u8;
                let hi: u8;
                asm!("in al, dx", in("dx") 0x40u16, lateout("al") lo, options(nomem, nostack));
                asm!("in al, dx", in("dx") 0x40u16, lateout("al") hi, options(nomem, nostack));
                let c = ((hi as u16) << 8) | lo as u16;
                if c == 0 || c == 0xFFFF && false {
                    // count wrapped to 0 => expired (mode 0 clamps at 0xFFFF? no:
                    // mode 0 terminal count = 0). c==0 means expired.
                    break;
                }
                if c == 0 {
                    break;
                }
            }
        }
    }

    pub fn current_count(&self) -> u32 {
        self.read(REG_TIMER_CUR)
    }
}

/// Read the APIC base physical address from IA32_APIC_BASE MSR (0x1B).
pub fn apic_base_paddr() -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        asm!("rdmsr", in("ecx") 0x1Bu32, out("eax") low, out("edx") high, options(nostack, nomem));
    }
    ((high as u64) << 32) | (low as u64 & 0xFFFF_F000)
}


/// Shared calibration result (set by the first BSP calibrate; the AP reuses
/// it — concurrent PIT calibrations corrupt each other's channel-2 one-shot).
pub static CALIBRATED_TPS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
/// Calibrate the LAPIC timer in ticks-per-second using the PIT at 0x40-0x43.
/// Runs the LAPIC timer once at divisor 16 while counting PIT ticks for ~50 ms.
pub fn calibrate(lapic: &Lapic) -> u64 {
    const PIT_HZ: u32 = 1_193_182;
    const CH2_GATE: u16 = 0x61;
    unsafe {
        // Channel 2, lo/hi, mode 0 (interrupt on terminal count) — one shot.
        outb(0x43, 0xB0);
        // ~50 ms worth of PIT ticks at full rate: PIT_HZ * 50 / 1000.
        let target = (PIT_HZ / 20) as u16; // 59659
        outb(0x42, target as u8);
        outb(0x42, (target >> 8) as u8);

        // Gate + speaker bits: enable channel 2 gate.
        let gate = inb(CH2_GATE);
        outb(CH2_GATE, (gate & !0x02) | 0x01);

        // Start LAPIC timer counting down from max.
        lapic.write(REG_LVT_TIMER, TIMER_VECTOR as u32 | (1 << 17)); // periodic, vector
        lapic.write(REG_DCR, 0xB); // /16
        lapic.write(REG_TIMER_INIT, 0xFFFF_FFFF);

        // Wait for PIT channel 2 to count out (status bit 5 in port 0x61).
        loop {
            if inb(CH2_GATE) & 0x20 != 0 {
                break;
            }
        }
        let remaining = lapic.current_count();
        lapic.timer_stop();

        // Restore gate.
        outb(CH2_GATE, gate);

        // ticks in 50ms -> per second: (0xFFFF_FFFF - remaining) * 20 (u64: no overflow)
        let elapsed = 0xFFFF_FFFFu64.wrapping_sub(remaining as u64);
        elapsed.saturating_mul(20)
    }
}

/// Busy-wait ~`us` microseconds via PIT channel 0 one-shot (mode 0).
pub fn wait_us(us: u32) {
    let ticks = ((us as u64) * 1193 + 999) / 1000; // ~1.193 MHz PIT
    unsafe {
        outb(0x43, 0x30); // ch0, lo/hi, mode 0
        outb(0x40, ticks as u8);
        outb(0x40, (ticks >> 8) as u8);
        loop {
            // Latch count (readback) then read two bytes.
            outb(0x43, 0x00);
            let lo = inb(0x40);
            let hi = inb(0x40);
            let c = ((hi as u16) << 8) | lo as u16;
            if c == 0 {
                break; // terminal count reached (mode 0 counts to 0)
            }
        }
    }
}

#[inline]
unsafe fn outb(port: u16, v: u8) {
    asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack));
}
#[inline]
unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack));
    v
}
