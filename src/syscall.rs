//! Syscall/sysret entry. The user task runs in the shared address space with
//! CPL=3; `syscall` lands here, the handler runs on the current task's kernel
//! stack, and `sysretq` returns to user code.

use crate::smp::{
    OFF_KERNEL_RSP, OFF_USER_R8, OFF_USER_R9, OFF_USER_R10, OFF_USER_RFLAGS, OFF_USER_RIP,
    OFF_USER_RSP,
};

pub const SYS_WRITE: u64 = 1;
pub const SYS_IPC_SEND: u64 = 2;
pub const SYS_IPC_RECV: u64 = 3;
pub const SYS_EXIT: u64 = 4;
#[cfg(feature = "bench")]
pub const SYS_BENCH: u64 = 5;
pub const SYS_TEST_EXIT: u64 = 6;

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
        "mov gs:[{ursp}], rsp",
        "mov gs:[{urip}], rcx",
        "mov gs:[{urfl}], r11",
        // User ABI: rax=num, rdi=a1, rsi=a2, rdx=a3, r10=a4. `syscall`
        // clobbers rcx (return RIP) and r11 (flags). Save every register the
        // SysV dispatcher call may clobber so user state survives the trap.
        "mov gs:[{userr8}], r8",
        "mov gs:[{userr9}], r9",
        "mov gs:[{userr10}], r10",
        "mov r8, r10",            // arg4 = user r10
        "mov rcx, rdx",           // arg3 = user rdx
        "mov rdx, rsi",           // arg2 = user rsi
        "mov rsi, rdi",           // arg1 = user rdi
        "mov rdi, rax",           // arg1 = syscall number
        "mov rsp, gs:[{krsp}]",
        "and rsp, -16",
        "sub rsp, 32",
        "mov [rsp], rdi",
        "mov [rsp+8], rsi",
        "mov [rsp+16], rdx",
        "mov [rsp+24], rcx",
        "call {handler}",
        "mov r8, gs:[{userr8}]",
        "mov r9, gs:[{userr9}]",
        "mov r10, gs:[{userr10}]",
        // Stack: [rsp]=num, +8=user rdi, +16=user rsi, +24=user rdx.
        // rax is left as the handler return value; RCX is reloaded from GS
        // below because `syscall` replaced it with the return RIP.
        "mov rdi, [rsp+8]",
        "mov rsi, [rsp+16]",
        "mov rdx, [rsp+24]",
        "add rsp, 32",
        "mov rsp, gs:[{ursp}]",
        "mov rcx, gs:[{urip}]",
        "mov r11, gs:[{urfl}]",
        "sysretq",
        ursp = const OFF_USER_RSP,
        urip = const OFF_USER_RIP,
        urfl = const OFF_USER_RFLAGS,
        userr8 = const OFF_USER_R8,
        userr9 = const OFF_USER_R9,
        userr10 = const OFF_USER_R10,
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
            crate::ipc::send_to_kernel(msg) as u64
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
            let r = match crate::ipc::recv_from_user() {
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
            // Terminate the calling user task; other tasks keep running.
            crate::sched::kill_current_task()
        }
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
