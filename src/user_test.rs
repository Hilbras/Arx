//! T11: execute a tiny CPL=3 task that enters the kernel through `syscall`
//! and exits through `sysretq`. Pages are in the shared PML4 with U/S set.

use crate::frame::FrameAlloc;
use crate::paging::{PFlags, PageManager};
use core::ptr;

const USER_CODE: u64 = 0x0000_0000_0040_0000;
const USER_STACK: u64 = 0x0000_0000_0040_1000;
const USER_MSG: u64 = 0x0000_0000_0040_3000;
const USER_STACK_TOP: u64 = 0x0000_0000_0040_2000;
const USER_PAGE_SIZE: u64 = 0x1000;

/// Upper bound for one CPL3 `SYS_WRITE`/IPC output copy. Every allowed user
/// region is one page, so a valid range can never span two of them.
pub const MAX_USER_IO_LEN: u64 = USER_PAGE_SIZE;

/// True only for a range fully contained in one of the CPL3 pages mapped by
/// T11. Syscalls call this before touching a user pointer so a bad pointer
/// cannot reach kernel memory or an unmapped page.
pub fn is_valid_user_range(ptr: u64, len: u64) -> bool {
    if len > MAX_USER_IO_LEN {
        return false;
    }
    let end = match ptr.checked_add(len) {
        Some(end) => end,
        None => return false,
    };
    [USER_CODE, USER_STACK, USER_MSG].iter().any(|&base| {
        ptr >= base && ptr < base + USER_PAGE_SIZE && end <= base + USER_PAGE_SIZE
    })
}

// mov eax,1 | mov edi,0x403000 | mov esi,5 | syscall
// cmp edi,0x403000 | jne bad | cmp esi,5 | jne bad | jmp ok
// bad: int3; int3
// ok: mov eax,SYS_TEST_EXIT(6) | syscall
//
// The compares verify that the syscall stub preserves user rdi/rsi across
// the dispatcher call; a shifted restore lands here as an int3 from CPL3.
#[cfg(not(feature = "bench"))]
static USER_BYTES: [u8; 44] = [
    0xb8, 0x01, 0x00, 0x00, 0x00,
    0xbf, 0x00, 0x30, 0x40, 0x00,
    0xbe, 0x05, 0x00, 0x00, 0x00,
    0x0f, 0x05,
    0x81, 0xff, 0x00, 0x30, 0x40, 0x00,
    0x75, 0x0a,
    0x81, 0xfe, 0x05, 0x00, 0x00, 0x00,
    0x75, 0x02,
    0xeb, 0x02,
    0xcc, 0xcc,
    0xb8, 0x06, 0x00, 0x00, 0x00,
    0x0f, 0x05,
];

// mov r12d,2000; loop: mov eax,SYS_BENCH; syscall; dec r12; jnz loop
// mov eax,SYS_TEST_EXIT(6); syscall
#[cfg(feature = "bench")]
static USER_BYTES: [u8; 25] = [
    0x41, 0xbc, 0xd0, 0x07, 0x00, 0x00,
    0xb8, 0x05, 0x00, 0x00, 0x00,
    0x0f, 0x05,
    0x49, 0xff, 0xcc,
    0x75, 0xf4,
    0xb8, 0x06, 0x00, 0x00, 0x00,
    0x0f, 0x05,
];

static mut PM: *mut PageManager = ptr::null_mut();
static mut FRAMES: *mut FrameAlloc = ptr::null_mut();

/// Called once from boot while `pm`/`frames` are still in scope. The boot
/// stack lives forever, so these pointers stay valid for the test task.
pub unsafe fn setup(pm: &mut PageManager, frames: &mut FrameAlloc) {
    PM = pm;
    FRAMES = frames;
}

unsafe fn map(vaddr: u64, flags: PFlags) {
    let frame = match (*FRAMES).alloc_frame() {
        Some(f) => f,
        None => crate::test::fail("T11 frame alloc failed"),
    };
    let _ = (*PM).map_page(vaddr, frame, flags);
}

pub unsafe fn run() -> ! {
    // Mask timer and disable interrupts BEFORE any page-table work. A tick
    // landing mid-setup context-switches away from this boot context and never
    // returns. T8/T9 already done, so stopping the clock here is safe.
    let lapic = crate::preempt::LAPIC_FOR_IRQ.load(core::sync::atomic::Ordering::SeqCst);
    if lapic != 0 {
        ((lapic + 0x320) as *mut u32).write_volatile(0x1_0000); // mask LVT timer
        ((lapic + 0xB0) as *mut u32).write_volatile(0); // EOI any pending tick
    }
    core::arch::asm!("cli", options(nostack));

    // Code page is writable only so boot code can copy the blob into it; it
    // stays executable (no NX) and is user-accessible via U/S.
    let user_exec = PFlags::PRESENT | PFlags::USER | PFlags::WRITABLE;
    let user_rw = PFlags::PRESENT | PFlags::USER | PFlags::WRITABLE | PFlags::NO_EXEC;
    map(USER_CODE, user_exec);
    map(USER_STACK, user_rw);
    map(USER_MSG, user_rw);

    ptr::copy_nonoverlapping(USER_BYTES.as_ptr(), USER_CODE as *mut u8, USER_BYTES.len());
    ptr::copy_nonoverlapping(b"hello".as_ptr(), USER_MSG as *mut u8, 5);

    let top = crate::sched::current_stack_top();
    crate::smp::set_kernel_rsp(top);

    // Reload CR3 so the parent-table U/S changes from map_page take effect.
    let cr3: u64;
    core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nostack));
    core::arch::asm!("mov cr3, {}", in(reg) cr3, options(nostack));

    #[cfg(feature = "bench")]
    crate::bench::mark_syscall_start();
    crate::syscall::jump_to_user(USER_CODE, USER_STACK_TOP, 0x202)
}
