//! x86_64 interrupt descriptor table + CPU exception handlers.
//!
//! Vectors 0-31 are CPU exceptions. Handler protocol (our own): a naked stub
//! builds RDI = &InterruptFrame (CPU-pushed area), RSI = vector, RDX = error
//! code (real or 0), then calls the Rust handler. Handlers dump state over
//! serial and halt — a CPU exception is fatal at this stage. Hardware IRQs
//! (vectors > 31) arrive with the APIC timer later in M3.

use core::arch::asm;
use core::arch::naked_asm;
use core::sync::atomic::Ordering;

#[repr(C)]
pub struct InterruptFrame {
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

/// IDT gate pair, SDM Vol 3 6.14 layout: interrupt gate, DPL 0, present,
/// selector 0x08 (kernel code).
#[repr(C, align(16))]
pub struct Idt {
    entries: [[u64; 2]; 256],
}

impl Idt {
    const fn entry(&mut self, vector: usize, handler: u64) {
        self.entries[vector][0] =
            (handler & 0xFFFF) | (0x0008u64 << 16) | (0x8E00u64 << 32) | ((handler >> 16) & 0xFFFF) << 48;
        self.entries[vector][1] = (handler >> 32) & 0xFFFF_FFFF;
    }
}

static mut IDT: Idt = Idt { entries: [[0; 2]; 256] };

#[allow(static_mut_refs)] // IDT is written once before any CPU uses it
pub unsafe fn init() {
    let handlers: [u64; 32] = [
        stub0 as *const () as u64, stub1 as *const () as u64, stub2 as *const () as u64, stub3 as *const () as u64,
        stub4 as *const () as u64, stub5 as *const () as u64, stub6 as *const () as u64, stub7 as *const () as u64,
        stub8 as *const () as u64, stub9 as *const () as u64, stub10 as *const () as u64, stub11 as *const () as u64,
        stub12 as *const () as u64, stub13 as *const () as u64, stub14 as *const () as u64, stub15 as *const () as u64,
        stub16 as *const () as u64, stub17 as *const () as u64, stub18 as *const () as u64, stub19 as *const () as u64,
        stub20 as *const () as u64, stub21 as *const () as u64, stub22 as *const () as u64, stub23 as *const () as u64,
        stub24 as *const () as u64, stub25 as *const () as u64, stub26 as *const () as u64, stub27 as *const () as u64,
        stub28 as *const () as u64, stub29 as *const () as u64, stub30 as *const () as u64, stub31 as *const () as u64,
    ];
    for (v, h) in handlers.iter().enumerate() {
        IDT.entry(v, *h);
    }
    // Timer vector (32) is registered separately by enable_preemption()
    // once the LAPIC is up.

    load();
}

/// Load the IDT on the calling CPU (shared read-only IDT table).
pub unsafe fn load() {
    let limit = (core::mem::size_of::<Idt>() - 1) as u64;
    let base = core::ptr::addr_of!(IDT) as u64;
    asm!(
        "sub rsp, 10",
        "mov [rsp], {limit:r}",
        "mov [rsp+2], {base}",
        "lidt [rsp]",
        "add rsp, 10",
        limit = in(reg) limit,
        base = in(reg) base,
        options(nostack)
    );
}

/// Register an arbitrary vector with a naked ISR (used for timer now, IRQs later).
#[allow(static_mut_refs)] // single-owner boot-time write
pub unsafe fn set_gate(vector: usize, handler: u64) {
    IDT.entry(vector, handler);
}

// ---- Naked stubs ----------------------------------------------------------------
// Stack on entry: [err?][rip][cs][rflags][rsp][ss] — err present only for
// vectors 8,10-14,17. Stub: align RDI at the CPU frame, RSI = vector,
// RDX = error (0 if none), call handler, halt on return (handlers don't).

macro_rules! stub_noerr {
    ($fn_name:ident, $vec:literal) => {
        #[unsafe(naked)]
        unsafe extern "C" fn $fn_name() -> ! {
            naked_asm!(
                "mov rdi, rsp",       // frame = [rip][cs][rflags][rsp][ss]
                "xor edx, edx",       // no error code
                concat!("mov esi, ", stringify!($vec)),
                "call {handler}",
                "cli",
                "1: hlt",
                "jmp 1b",
                handler = sym exc_dispatch,
            );
        }
    };
}

macro_rules! stub_err {
    ($fn_name:ident, $vec:literal) => {
        #[unsafe(naked)]
        unsafe extern "C" fn $fn_name() -> ! {
            naked_asm!(
                "pop rdx",            // error code off the stack
                "mov rdi, rsp",       // frame sits above the error code
                concat!("mov esi, ", stringify!($vec)),
                "call {handler}",
                "cli",
                "1: hlt",
                "jmp 1b",
                handler = sym exc_dispatch,
            );
        }
    };
}

stub_noerr!(stub0, 0);   // #DE divide error
stub_noerr!(stub1, 1);   // #DB debug
stub_noerr!(stub2, 2);   // NMI
stub_noerr!(stub3, 3);   // #BP breakpoint
stub_noerr!(stub4, 4);   // #OF overflow
stub_noerr!(stub5, 5);   // #BR bound range
stub_noerr!(stub6, 6);   // #UD invalid opcode
stub_noerr!(stub7, 7);   // #NM device not available
stub_err!(stub8, 8);     // #DF double fault
stub_noerr!(stub9, 9);   // #MF (legacy)
stub_err!(stub10, 10);   // #TS invalid TSS
stub_err!(stub11, 11);   // #NP segment not present
stub_err!(stub12, 12);   // #SS stack fault
stub_err!(stub13, 13);   // #GP general protection
#[cfg(feature = "bench")]
#[unsafe(naked)]
unsafe extern "C" fn stub14() -> ! {
    core::arch::naked_asm!(
        // Same-CPL #PF: CPU pushed [error][rip][cs][rflags].
        "push rax", "push rbx", "push rcx", "push rdx",
        "push rsi", "push rdi", "push rbp",
        "push r8", "push r9", "push r10", "push r11",
        "push r12", "push r13", "push r14", "push r15",
        "mov rdi, rsp",
        "add rdi, 128",        // frame = rip, above 15 saved GPRs + error
        "mov rsi, [rsp+120]",  // error code
        "call {handler}",
        "pop r15", "pop r14", "pop r13", "pop r12",
        "pop r11", "pop r10", "pop r9", "pop r8",
        "pop rbp", "pop rdi", "pop rsi", "pop rdx",
        "pop rcx", "pop rbx", "pop rax",
        "add rsp, 8",          // discard error code
        "iretq",               // benchmark demand fault resolved; resume
        handler = sym pf_dispatch,
    );
}
#[cfg(not(feature = "bench"))]
stub_err!(stub14, 14);   // #PF page fault
stub_noerr!(stub15, 15); // reserved
stub_noerr!(stub16, 16); // #MF x87
stub_err!(stub17, 17);   // #AC alignment
stub_noerr!(stub18, 18); // #MC machine check
stub_noerr!(stub19, 19); // #XF SIMD FP
stub_noerr!(stub20, 20); // #VE virtualization
stub_noerr!(stub21, 21); // #CP control protection (has err on some CPUs; rare)
stub_noerr!(stub22, 22); // reserved
stub_noerr!(stub23, 23); // reserved
stub_noerr!(stub24, 24); // reserved
stub_noerr!(stub25, 25); // reserved
stub_noerr!(stub26, 26); // reserved
stub_noerr!(stub27, 27); // reserved
stub_noerr!(stub28, 28); // reserved
stub_noerr!(stub29, 29); // #VC / reserved
stub_noerr!(stub30, 30); // #SX / reserved
stub_noerr!(stub31, 31); // reserved

#[cfg(feature = "bench")]
extern "C" fn pf_dispatch(frame: &InterruptFrame, error: u64) {
    if crate::bench::handle_page_fault() {
        return;
    }
    exc_dispatch(frame, 14, error);
}

/// Set by T6 immediately before triggering #DE so the handler knows the
/// exception is intentional and can finish the test instead of halting.
pub static EXC_TEST_PENDING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Common Rust dispatch: dump + halt, or complete an intentional-fault test.
extern "C" fn exc_dispatch(frame: &InterruptFrame, vector: u64, error: u64) {
    // M6: an injected fault in the block-driver task kills only that task.
    // The armed task id prevents another task's #PF from consuming the flag
    // when a timer preempts the driver between arming and faulting.
    let fault_task = crate::virtio_blk::DRIVER_FAULT_TASK.load(Ordering::SeqCst);
    if vector == 14
        && fault_task != 0
        && fault_task == crate::sched::current_task_id()
        && crate::virtio_blk::DRIVER_FAULT_PENDING.swap(false, Ordering::SeqCst)
    {
        crate::virtio_blk::DRIVER_FAULT_TASK.store(0, Ordering::SeqCst);
        crate::kprintln!("T14 driver #PF contained, core survives: PASS");
        crate::virtio_blk::DRIVER_FAULTED.store(true, Ordering::SeqCst);
        crate::sched::kill_current_task();
    }

    // CPL=3 fault: contain it by killing the user task (TSS.RSP0 supplied the
    // kernel stack). The kernel keeps running for other tasks.
    if frame.cs & 3 == 3 {
        crate::kprintln!("\n=== USER EXCEPTION {} === rip={:#018x}", vector, frame.rip);
        if vector == 14 {
            let cr2: u64;
            unsafe { asm!("mov {}, cr2", out(reg) cr2, options(nostack)); }
            crate::kprintln!("user page-fault addr (CR2) = {:#018x}", cr2);
        }
        crate::sched::kill_current_task();
    }

    crate::kprintln!("\n=== CPU EXCEPTION {} ===", vector);
    crate::kprintln!("rip={:#018x} cs={:#x} rflags={:#x}", frame.rip, frame.cs, frame.rflags);
    crate::kprintln!("rsp={:#018x} ss={:#x}", frame.rsp, frame.ss);
    crate::kprintln!("error_code={:#x}", error);
    if vector == 14 {
        let cr2: u64;
        let cr3: u64;
        unsafe {
            asm!("mov {}, cr2", out(reg) cr2, options(nostack));
            asm!("mov {}, cr3", out(reg) cr3, options(nostack));
        }
        crate::kprintln!("page-fault addr (CR2) = {:#018x}", cr2);
        crate::kprintln!("CR3 = {:#018x}", cr3);
        crate::kprintln!(
            "PF cause: {} {} {}",
            if error & 1 != 0 { "present" } else { "not-present" },
            if error & 2 != 0 { "write" } else { "read" },
            if error & 4 != 0 { "user" } else { "kernel" }
        );
    }

    // Intentional test fault (T6): resume the test run instead of halting.
    if EXC_TEST_PENDING.swap(false, core::sync::atomic::Ordering::SeqCst) {
        crate::kprintln!("T6 #DE caught by IDT: PASS");
        // Jump back into run_self_tests via the test module's resume path:
        // simplest correct behavior is to finish the test suite here.
        crate::run_self_tests_resume();
    }

    crate::kprintln!("state dumped — halting");
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}
