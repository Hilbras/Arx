//! Syscall/sysret entry. The user task runs in the shared address space with
//! CPL=3; `syscall` lands here, the handler runs on the current task's kernel
//! stack, and `sysretq` returns to user code.

use crate::smp::{OFF_KERNEL_RSP, OFF_SCRATCH_RSP};

pub const SYS_WRITE: u64 = 1;
pub const SYS_IPC_SEND: u64 = 2;
pub const SYS_IPC_RECV: u64 = 3;
pub const SYS_EXIT: u64 = 4;
#[cfg(feature = "bench")]
pub const SYS_BENCH: u64 = 5;
pub const SYS_TEST_EXIT: u64 = 6;
pub const SYS_SPAWN: u64 = 7;
pub const SYS_WAIT: u64 = 8;

const SYSCALL_ERR: u64 = u64::MAX;

const MSR_STAR: u32 = 0xC000_0081;
const MSR_LSTAR: u32 = 0xC000_0082;
const MSR_SFMASK: u32 = 0xC000_0084;
const MSR_EFER: u32 = 0xC000_0080;

unsafe fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    core::arch::asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nostack));
    (u64::from(hi) << 32) | u64::from(lo)
}

unsafe fn wrmsr(msr: u32, value: u64) {
    core::arch::asm!(
        "wrmsr",
        in("ecx") msr,
        in("eax") value as u32,
        in("edx") (value >> 32) as u32,
        options(nostack)
    );
}

/// STAR: syscall CS=0x08/SS=0x10; sysret CS=0x28|3 (0x2b) / SS=0x20|3 (0x23).
/// LSTAR is the entry stub; SFMASK clears IF/TF/DF on entry so user-controlled
/// flags cannot single-step or reverse string ops in kernel.
pub unsafe fn init() {
    wrmsr(MSR_STAR, (0x1Bu64 << 48) | (0x08u64 << 32));
    wrmsr(MSR_LSTAR, syscall_entry as *const () as u64);
    wrmsr(MSR_SFMASK, (1 << 9) | (1 << 8) | (1 << 10));
    wrmsr(MSR_EFER, rdmsr(MSR_EFER) | 1); // SCE
}

/// CPU entry point for `syscall`. Saves the user context in GS-based per-CPU
/// slots and on the kernel stack, calls the Rust dispatcher on the current
/// task's kernel stack, then restores the context and returns with `sysretq`.
#[unsafe(naked)]
unsafe extern "C" fn syscall_entry() -> ! {
    core::arch::naked_asm!(
        // Save user RSP in the per-CPU scratch slot (no context switch can
        // happen between here and the stack switch: IF=0 on syscall entry).
        "mov gs:[{scratch}], rsp",
        "mov rsp, gs:[{krsp}]",
        "and rsp, -16",
        "sub rsp, 80",
        // Frame: [0]=rip [8]=rflags [16]=rsp [24]=r8 [32]=r9 [40]=r10
        //        [48]=rdi [56]=rsi [64]=rdx
        "mov [rsp], rcx",
        "mov [rsp+8], r11",
        "mov rcx, gs:[{scratch}]",
        "mov [rsp+16], rcx",
        "mov [rsp+24], r8",
        "mov [rsp+32], r9",
        "mov [rsp+40], r10",
        "mov [rsp+48], rdi",
        "mov [rsp+56], rsi",
        "mov [rsp+64], rdx",
        // SysV dispatch(num, a1, a2, a3, a4)
        "mov r8, r10",
        "mov rcx, rdx",
        "mov rdx, rsi",
        "mov rsi, rdi",
        "mov rdi, rax",
        "call {handler}",
        // Restore user context (RAX = return value).
        "mov rdi, [rsp+48]",
        "mov rsi, [rsp+56]",
        "mov rdx, [rsp+64]",
        "mov r8, [rsp+24]",
        "mov r9, [rsp+32]",
        "mov r10, [rsp+40]",
        "mov rcx, [rsp]",
        "mov r11, [rsp+8]",
        "mov rsp, [rsp+16]",
        "sysretq",
        scratch = const OFF_SCRATCH_RSP,
        krsp = const OFF_KERNEL_RSP,
        handler = sym dispatch,
    );
}

extern "C" fn dispatch(num: u64, a1: u64, a2: u64, a3: u64) -> u64 {
    match num {
        SYS_WRITE => {
            if !crate::user_test::is_valid_user_read_range(a1, a2) {
                return SYSCALL_ERR;
            }
            unsafe { crate::cpu::stac() };
            let bytes = unsafe { core::slice::from_raw_parts(a1 as *const u8, a2 as usize) };
            let mut ok = true;
            if let Ok(s) = core::str::from_utf8(bytes) {
                for ch in s.chars() {
                    if ch.is_control() && ch != '\n' && ch != '\r' && ch != '\t' {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    crate::kprintln!("{}", s);
                }
            }
            unsafe { crate::cpu::clac() };
            if ok { a2 } else { SYSCALL_ERR }
        }
        SYS_IPC_SEND => {
            let msg = crate::ipc::Msg { seq: a1, payload: a2 };
            crate::process::ipc_send_current(msg) as u64
        }
        SYS_IPC_RECV => {
            // ABI: a3 is user `rdx` (see syscall_entry). `Msg` has two u64
            // fields, so copy the whole struct to that validated CPL3 output
            // pointer instead of truncating it into the return value. T11's
            // byte blob stays unchanged; no extra CPL3 test is added here.
            let out = a3;
            let len = core::mem::size_of::<crate::ipc::Msg>() as u64;
            if !crate::user_test::is_valid_user_write_range(out, len) {
                return SYSCALL_ERR;
            }
            unsafe { crate::cpu::stac() };
            let r = match crate::process::ipc_recv_current() {
                Some(msg) => {
                    unsafe { core::ptr::write_unaligned(out as *mut crate::ipc::Msg, msg) };
                    0
                }
                None => SYSCALL_ERR,
            };
            unsafe { crate::cpu::clac() };
            r
        }
        #[cfg(feature = "bench")]
        SYS_BENCH => 0,
        SYS_EXIT => {
            // Terminate the calling task/process; exit code is in a1.
            crate::process::exit_current(a1)
        }
        SYS_SPAWN => {
            // Spawn a child process from a code blob in the caller's readable page.
            if a2 == 0 || a2 > crate::user_test::MAX_USER_IO_LEN
                || !crate::user_test::is_valid_user_read_range(a1, a2)
            {
                return SYSCALL_ERR;
            }
            let mut buf = alloc::vec![0u8; a2 as usize];
            unsafe {
                crate::cpu::stac();
                core::ptr::copy_nonoverlapping(a1 as *const u8, buf.as_mut_ptr(), a2 as usize);
                crate::cpu::clac();
            }
            let pid = match crate::process::create(&buf) {
                Some(pid) => pid,
                None => return SYSCALL_ERR,
            };
            if !crate::process::start(pid) {
                return SYSCALL_ERR;
            }
            pid
        }
        SYS_WAIT => match crate::process::wait(a1) {
            Some(code) => code,
            None => SYSCALL_ERR,
        },
        SYS_TEST_EXIT => {
            // Test-only backdoor: only the kernel-armed T11 user task may exit
            // the harness; any other CPL=3 caller gets an error.
            if !crate::user_test::test_exit_armed() {
                return SYSCALL_ERR;
            }
            #[cfg(feature = "bench")]
            crate::bench::report_syscall();
            crate::kprintln!("T11 user-mode syscall round-trip: PASS");
            crate::test::ok();
        }
        _ => SYSCALL_ERR,
    }
}

/// Drop from CPL=0 into the user task. RCX=entry RIP, R11=user RFLAGS,
/// RSP=user stack. Caller must have set GS kernel_rsp and stopped interrupts.
#[unsafe(naked)]
pub unsafe extern "C" fn jump_to_user(rip: u64, rsp: u64, rflags: u64) -> ! {
    core::arch::naked_asm!(
        "mov rcx, rdi",
        "mov r11, rdx",
        "mov rsp, rsi",
        "sysretq",
        "ud2"
    );
}
