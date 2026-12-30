//! True preemption: the LAPIC timer ISR force-yields the running task.
//!
//! Flow on timer tick (interrupts were enabled in task context):
//!   timer_stub (naked): push 15 GPRs -> call timer_c(&TrapFrame)
//!     timer_c: EOI, sched::preempt_tick(frame) — may switch away; when this
//!     task is resumed, preempt_tick returns and so does timer_c
//!   timer_stub: pop 15 GPRs -> iretq
//!
//! The trapframe lives on the interrupted task's kernel stack. preempt_tick
//! stores that stack pointer as the task's resume rsp, so a later switch_to
//! resumes INTO timer_c's return path (callee-saved regs are in the task's
//! saved image, GPR state is in the trapframe on the stack) — the pops+iret
//! then restore the interrupted context exactly.
//!
//! Interrupts: cli happens implicitly via the IDT interrupt gate (IF cleared
//! by CPU on delivery); iretq restores IF from the saved rflags.

/// Full GPR trapframe pushed by timer_stub (15 pushes = 120 bytes), with the
/// CPU-pushed [rip][cs][rflags][rsp][ss] above it (another 40 bytes).
#[repr(C)]
pub struct TrapFrame {
    pub rax: u64, pub rbx: u64, pub rcx: u64, pub rdx: u64,
    pub rsi: u64, pub rdi: u64, pub rbp: u64,
    pub r8: u64, pub r9: u64, pub r10: u64, pub r11: u64,
    pub r12: u64, pub r13: u64, pub r14: u64, pub r15: u64,
}

/// LAPIC virtual address for the ISR, set once before the timer starts.
/// Stored by value (vaddr) to avoid dangling pointers into task stacks.
pub static LAPIC_FOR_IRQ: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);


#[unsafe(naked)]
unsafe extern "C" fn timer_stub() {
    core::arch::naked_asm!(
        // CPU pushed [rip][cs][rflags]; IF already cleared by the gate.
        "push rax", "push rbx", "push rcx", "push rdx",
        "push rsi", "push rdi", "push rbp",
        "push r8", "push r9", "push r10", "push r11",
        "push r12", "push r13", "push r14", "push r15",
        "mov rdi, rsp",                 // arg: &TrapFrame
        "call {c}",                     // timer_c: EOI + preempt (may switch)
        "pop r15", "pop r14", "pop r13", "pop r12",
        "pop r11", "pop r10", "pop r9", "pop r8",
        "pop rbp", "pop rdi", "pop rsi", "pop rdx",
        "pop rcx", "pop rbx", "pop rax",
        "iretq",
        c = sym timer_c,
    );
}

/// Rust body of the timer ISR. May return (no other task ready -> iret in
/// place) or switch away and be resumed here later.
extern "C" fn timer_c(frame: &TrapFrame) {
    let v = LAPIC_FOR_IRQ.load(core::sync::atomic::Ordering::SeqCst);
    if v != 0 {
        lapic_eoi(v);
    }
    crate::sched::preempt_tick(frame);
    // Returning pops nothing here: the naked stub does the pops + iretq.
    // (When preempt_tick switched away and back, we resume here with the
    // task's callee-saved regs restored by switch_to — the GPRs in the
    // trapframe are still on the stack and get popped by the stub.)
    core::hint::black_box(frame);
}

pub fn lapic_eoi(vaddr: u64) {
    if vaddr != 0 {
        unsafe { (vaddr as *mut u32).add(0xB0 / 4).write_volatile(0) };
    }
}

/// Expose the naked stub address for IDT registration.
pub fn timer_stub_addr() -> u64 {
    timer_stub as *const () as u64
}

/// Hook so T8 can assert ticks actually happened.
pub static TIMER_TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Per-CPU timer interrupt counters (indexed by CPU index, up to 32 CPUs).
pub static PER_CPU_TIMER_TICKS: [core::sync::atomic::AtomicU64; 32] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 32];
