//! Legacy 8259 PIC management.
//!
//! SeaBIOS leaves the PIC enabled with the PIT (IRQ0) unmasked; IRQ0 maps to
//! vector 8 by default, which collides with our exception gates. We use the
//! LAPIC timer exclusively, so the PIC gets fully masked and its interrupts
//! never reach the CPU (APIC mode: we don't even need IMCR — masking the IMRs
//! is enough since our gates never ack the PIC).

use core::arch::asm;

#[inline]
unsafe fn outb(port: u16, v: u8) {
    asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack));
}

/// Mask all interrupt lines on both PIC controllers (master + slave).
pub fn mask_all() {
    unsafe {
        outb(0x21, 0xFF); // master IMR: IRQ0-7 masked
        outb(0xA1, 0xFF); // slave IMR: IRQ8-15 masked
    }
}
