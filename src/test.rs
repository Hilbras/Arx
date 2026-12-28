//! QEMU test infrastructure: isa-debug-exit device + serial self-test reporting.
//!
//! `ok()` exits QEMU with code 33, `fail()` with 66. A test harness script
//! asserts the exit code, so CI can verify boots without parsing logs.

use crate::serial::outb;

/// isa-debug-exit port: writing a byte here terminates QEMU with (val | 1<<6).
const TEST_EXIT_PORT: u16 = 0xF4;

pub const EXIT_OK: u8 = 33; // (0x20 | 0x41) -> qemu exit code 33
pub const EXIT_FAIL: u8 = 66; // (0x40 | 0x41)

pub fn qemu_exit(code: u8) -> ! {
    unsafe { outb(TEST_EXIT_PORT, code) };
    loop {
        // If the device is missing (non-test boot), halt forever instead of
        // wandering into undefined behavior.
        unsafe { crate::serial::putc(b'x') };
        core::hint::spin_loop();
    }
}

pub fn ok() -> ! {
    crate::kprintln!("\nTEST RESULT: PASS");
    qemu_exit(EXIT_OK)
}

pub fn fail(msg: &str) -> ! {
    crate::kprintln!("\nTEST RESULT: FAIL — {}", msg);
    qemu_exit(EXIT_FAIL)
}

/// Assert `cond`, else exit-fail with a message.
pub fn check(cond: bool, msg: &str) {
    if !cond {
        fail(msg);
    }
}
