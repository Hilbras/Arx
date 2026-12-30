//! T11: execute a tiny CPL=3 task that enters the kernel through `syscall`
//! and exits through `sysretq`. Pages are in the shared PML4 with U/S set.
//!
//! Hardening: the code page is mapped read-only + executable (W^X); syscall
//! pointer checks distinguish readable pages from writable pages; the
//! `SYS_TEST_EXIT` backdoor is armed only right before this task starts.

use crate::frame::FrameAlloc;
#[cfg(not(feature = "soak"))]
use crate::paging::PFlags;
use crate::paging::PageManager;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const USER_CODE: u64 = 0x0000_0000_0040_0000;
const USER_STACK: u64 = 0x0000_0000_0040_1000;
const USER_MSG: u64 = 0x0000_0000_0040_3000;
#[cfg(not(feature = "soak"))]
const USER_STACK_TOP: u64 = 0x0000_0000_0040_2000;
const USER_PAGE_SIZE: u64 = 0x1000;

/// Upper bound for one CPL3 `SYS_WRITE`/IPC output copy. Every allowed user
/// region is one page, so a valid range can never span two of them.
pub const MAX_USER_IO_LEN: u64 = USER_PAGE_SIZE;

static TEST_EXIT_ARMED: AtomicBool = AtomicBool::new(false);

fn range_in_pages(ptr: u64, len: u64, pages: &[u64]) -> bool {
    if len > MAX_USER_IO_LEN {
        return false;
    }
    let end = match ptr.checked_add(len) {
        Some(end) => end,
        None => return false,
    };
    pages.iter().any(|&base| {
        ptr >= base && ptr < base + USER_PAGE_SIZE && end <= base + USER_PAGE_SIZE
    })
}

/// Readable CPL3 pages (code, stack, message).
pub fn is_valid_user_read_range(ptr: u64, len: u64) -> bool {
    range_in_pages(ptr, len, &[USER_CODE, USER_STACK, USER_MSG])
}

/// Writable CPL3 pages (stack, message) — excludes read-only code.
pub fn is_valid_user_write_range(ptr: u64, len: u64) -> bool {
    range_in_pages(ptr, len, &[USER_STACK, USER_MSG])
}

/// True only while the T11 test task is the running CPL=3 task.
pub fn test_exit_armed() -> bool {
    TEST_EXIT_ARMED.load(Ordering::SeqCst)
}

// mov eax,1 | mov edi,0x403000 | mov esi,5 | syscall
// cmp edi,0x403000 | jne bad | cmp esi,5 | jne bad | jmp ok
// bad: int3; int3
// ok: mov eax,SYS_TEST_EXIT(6) | syscall
#[cfg(not(feature = "bench"))]
#[cfg(not(feature = "soak"))]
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
#[cfg(not(feature = "soak"))]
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

#[cfg(not(feature = "soak"))]
unsafe fn alloc_frame() -> u64 {
    (*FRAMES).alloc_frame().unwrap_or_else(|| crate::test::fail("T11 frame alloc failed"))
}

#[cfg(not(feature = "soak"))]
unsafe fn map_at(pm: &mut PageManager, vaddr: u64, paddr: u64, flags: PFlags) {
    if pm.map_page(vaddr, paddr, flags).is_none() {
        crate::test::fail("T11 map_page failed");
    }
}

#[cfg(not(feature = "soak"))]
pub unsafe fn run() -> ! {
    // Mask timer and disable interrupts BEFORE any page-table work. A tick
    // landing mid-setup context-switches away from this boot context and never
    // returns. T8/T9 already done, so stopping the clock here is safe.
    let lapic = crate::preempt::LAPIC_FOR_IRQ.load(Ordering::SeqCst);
    if lapic != 0 {
        ((lapic + 0x320) as *mut u32).write_volatile(0x1_0000); // mask LVT timer
        ((lapic + 0xB0) as *mut u32).write_volatile(0); // EOI any pending tick
    }
    core::arch::asm!("cli", options(nostack));

    // User task gets its own PML4 (kernel mappings shared supervisor-only) so
    // user mappings never mutate the kernel's shared page tables.
    let user_pml4 = (*PM)
        .clone_pml4_for_user()
        .unwrap_or_else(|| crate::test::fail("T11 clone user PML4 failed"));
    let mut upm = PageManager::from_pml4(user_pml4, FRAMES);

    // Code page: copy the blob through the identity map, then map it RX-only
    // (PRESENT|USER, no WRITABLE, no NX) for the user task.
    let code = alloc_frame();
    ptr::copy_nonoverlapping(USER_BYTES.as_ptr(), code as *mut u8, USER_BYTES.len());
    map_at(&mut upm, USER_CODE, code, PFlags::PRESENT | PFlags::USER);

    let stack = alloc_frame();
    map_at(
        &mut upm,
        USER_STACK,
        stack,
        PFlags::PRESENT | PFlags::USER | PFlags::WRITABLE | PFlags::NO_EXEC,
    );

    let msg = alloc_frame();
    ptr::copy_nonoverlapping(b"hello".as_ptr(), msg as *mut u8, 5);
    map_at(
        &mut upm,
        USER_MSG,
        msg,
        PFlags::PRESENT | PFlags::USER | PFlags::WRITABLE | PFlags::NO_EXEC,
    );

    let top = crate::sched::current_stack_top();
    crate::smp::set_kernel_rsp(top);
    crate::gdt::set_rsp0(top);

    TEST_EXIT_ARMED.store(true, Ordering::SeqCst);
    // Activate the user PML4 (it contains the kernel mappings).
    upm.switch_to();
    #[cfg(feature = "bench")]
    crate::bench::mark_syscall_start();
    crate::syscall::jump_to_user(USER_CODE, USER_STACK_TOP, 0x202)
}
