//! Serial console (COM1, 16550 UART) + early formatting.
//!
//! COM1 works before any paging/heap setup: PIO ports are always available in
//! long mode with our identity map. All kernel logging funnels through here.

use core::arch::asm;
use core::fmt::{Arguments, Result, Write};
use core::sync::atomic::{AtomicBool, Ordering};

pub const COM1: u16 = 0x3F8;
static PRINT_LOCK: AtomicBool = AtomicBool::new(false);

#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
}

#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack));
    value
}

#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack));
}

#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack));
    value
}

#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack));
}

#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack));
    value
}

pub unsafe fn init() {
    outb(COM1 + 1, 0x00); // disable interrupts while configuring
    outb(COM1 + 3, 0x80); // enable DLAB (set baud divisor)
    outb(COM1 + 0, 0x01); // divisor low byte = 1 -> 115200 baud
    outb(COM1 + 2, 0xC7); // enable + clear FIFOs, 8 bits, no parity, 1 stop
    outb(COM1 + 3, 0x03); // disable DLAB, 8N1
    outb(COM1 + 4, 0x0B); // DTR | RTS | Out2 enabled
}

pub unsafe fn putc(b: u8) {
    while inb(COM1 + 5) & 0x20 == 0 {
        // wait for transmit holding register empty (bit 5 of Line Status)
    }
    outb(COM1, b);
}

pub struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> Result {
        unsafe {
            for c in s.bytes() {
                if c == b'\n' {
                    putc(b'\r');
                }
                putc(c);
            }
        }
        Ok(())
    }
}

/// Write `args` to COM1. Safe to call before the heap exists. The atomic lock
/// keeps whole lines from different CPUs from interleaving.
pub fn print(args: Arguments) {
    while PRINT_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    Serial.write_fmt(args).ok();
    PRINT_LOCK.store(false, Ordering::Release);
}

/// Break a held print lock (panic path only) so panic output cannot deadlock.
pub fn force_unlock() {
    PRINT_LOCK.store(false, Ordering::Release);
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => { $crate::serial::print(format_args!($($arg)*)) };
}

/// Like `kprint!` with a newline.
#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprint!("\n") };
    ($($arg:tt)*) => { $crate::kprint!("{}\n", format_args!($($arg)*)) };
}
