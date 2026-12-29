//! Tasks, kernel stacks, context switching, and the preemptive scheduler.
//!
//! Design: every task lives in an arena (SlotId -> Box<Task>) so pointers into
//! tasks stay valid without hand-rolled pinning. The run queue holds SlotIds
//! (FIFO round-robin). `current` is the scheduled task's SlotId. Context switch
//! saves callee-saved regs + rsp into Task.rsp via switch_to (task_switch.s).
//!
//! New-task stacks are built so the first switch lands in `task_entry`
//! trampoline with the fn pointer in R12 (callee-saved, survives the switch).
//! When a task fn returns, the trampoline marks Finished and yields; finished
//! tasks are reaped (Box dropped) by the scheduler loop.
//!
//! Preemption: LAPIC timer vector 32 ISR force-yields. Single-core for M3;
//! M4 moves the queue into per-CPU structures.

use core::arch::asm;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use crate::spin::Mutex;

pub const KERNEL_STACK_SIZE: usize = 32 * 1024;

extern "C" {
    fn switch_to(prev: *mut Task, next: *mut Task);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskState {
    Ready,
    Running,
    Finished,
}

/// repr(C): task_switch.s hard-codes the rsp field at offset 8; Rust field
/// reordering would silently break the context switch.
#[repr(C)]
pub struct Task {
    pub id: u64,
    pub rsp: u64,
    pub pml4: u64,
    pub state: TaskState,
    pub stack: Box<[u8]>,
    pub ticks: u64,
}

// Compile-time guards for the assembly contract: rsp at 8, pml4 at 16.
const _: () = assert!(core::mem::offset_of!(Task, rsp) == 8);
const _: () = assert!(core::mem::offset_of!(Task, pml4) == 16);

type SlotId = u64;

/// Point syscall kernel stack and TSS.RSP0 at the task being switched to.
fn set_active_stack(t: &Task) {
    let top = t.stack.as_ptr() as u64 + t.stack.len() as u64;
    unsafe {
        crate::smp::set_kernel_rsp(top);
        crate::gdt::set_rsp0(top);
    }
}

struct SchedState {
    arena: BTreeMap<SlotId, Box<Task>>,
    queue: Vec<SlotId>, // Ready SlotIds in round-robin order
    current: Option<SlotId>,
    next_id: u64,
}

static SCHED: Mutex<SchedState> = Mutex::new(SchedState {
    arena: BTreeMap::new(),
    queue: Vec::new(),
    current: None,
    next_id: 1,
});

/// Stored by task_entry trampoline: the SlotId of the currently-running task,
/// so the trampoline can mark the right task finished (it has no args).
static CURRENT_SLOT: Mutex<Option<SlotId>> = Mutex::new(None);

pub fn spawn(f: fn()) -> u64 {
    let pml4 = crate::paging::current_pml4();
    spawn_with_pml4(f, pml4)
}

/// Spawn a task with an explicit top-level page table. The context switch
/// loads this PML4, so a driver can run in its own address space.
pub fn spawn_with_pml4(f: fn(), pml4: u64) -> u64 {
    let mut s = SCHED.lock();
    let id = s.next_id;
    s.next_id += 1;
    let t = Task::spawn(id, f, pml4);
    s.arena.insert(id, t);
    s.queue.push(id);
    id
}

/// Spawn a task taking one u64 argument, on the current PML4.
pub fn spawn_with_arg(f: fn(u64), arg: u64) -> u64 {
    spawn_with_arg_pml4(f, arg, crate::paging::current_pml4())
}

/// Spawn a task taking one u64 argument, with an explicit PML4.
pub fn spawn_with_arg_pml4(f: fn(u64), arg: u64, pml4: u64) -> u64 {
    let mut s = SCHED.lock();
    let id = s.next_id;
    s.next_id += 1;
    let t = Task::spawn_arg(id, f, arg, pml4);
    s.arena.insert(id, t);
    s.queue.push(id);
    id
}

impl Task {
    /// Build a fresh kernel stack matching task_switch.s's saved-register
    /// image, so the first switch_to rets into task_entry with the fn
    /// pointer in R12 (switch_to pops r12 from the image).
    fn spawn(id: u64, f: fn(), pml4: u64) -> Box<Task> {
        let mut stack = alloc::vec![0u8; KERNEL_STACK_SIZE].into_boxed_slice();
        let top = stack.as_mut_ptr() as u64 + KERNEL_STACK_SIZE as u64;

        // Image (ascending addresses), matching switch_to's pops:
        //   rbx, rbp, r15, r14, r13, r12, [retaddr = task_entry]
        let entry = ((top - 8) & !0xF) as *mut u64;
        unsafe {
            // switch_to pops ascending: r12, r13, r14, r15, rbp, rbx, retaddr.
            // With rsp = entry-48 that places r12 at entry-48 ... rbx at entry-8.
            let slot = |off: u64| ((entry as u64) - off) as *mut u64;
            slot(48).write_volatile(f as u64);  // r12 <- fn ptr
            slot(40).write_volatile(0);         // r13
            slot(32).write_volatile(0);         // r14
            slot(24).write_volatile(0);         // r15
            slot(16).write_volatile(0);         // rbp
            slot(8).write_volatile(0);          // rbx
            entry.write_volatile(task_entry as u64); // retaddr
        }
        Box::new(Task {
            id,
            rsp: (entry as u64) - 48,
            pml4,
            state: TaskState::Ready,
            stack,
            ticks: 0,
        })
    }

    /// Same as `spawn` but carries one argument in r13 for task_entry_arg.
    fn spawn_arg(id: u64, f: fn(u64), arg: u64, pml4: u64) -> Box<Task> {
        let mut stack = alloc::vec![0u8; KERNEL_STACK_SIZE].into_boxed_slice();
        let top = stack.as_mut_ptr() as u64 + KERNEL_STACK_SIZE as u64;
        let entry = ((top - 8) & !0xF) as *mut u64;
        unsafe {
            let slot = |off: u64| ((entry as u64) - off) as *mut u64;
            slot(48).write_volatile(f as u64); // r12 <- fn ptr
            slot(40).write_volatile(arg);      // r13 <- argument
            slot(32).write_volatile(0);        // r14
            slot(24).write_volatile(0);        // r15
            slot(16).write_volatile(0);        // rbp
            slot(8).write_volatile(0);         // rbx
            entry.write_volatile(task_entry_arg as u64);
        }
        Box::new(Task {
            id,
            rsp: (entry as u64) - 48,
            pml4,
            state: TaskState::Ready,
            stack,
            ticks: 0,
        })
    }
}

/// Entry trampoline for tasks with one argument (r13).
#[unsafe(naked)]
unsafe extern "C" fn task_entry_arg() -> ! {
    core::arch::naked_asm!(
        "push r12",
        "mov rdi, r12",
        "mov rsi, r13",
        "call {run}",
        "call {finish}",
        "1: hlt",
        "jmp 1b",
        run = sym task_run_arg,
        finish = sym task_finish_current,
    );
}

extern "C" fn task_run_arg(f: fn(u64), arg: u64) {
    unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
    f(arg);
}

/// Trampoline: switch_to rets here on a task's first scheduling. R12 holds
/// the fn pointer (stashed in the initial image by spawn). Calls it, then
/// marks this task finished and yields — Finished tasks are never resumed.
#[unsafe(naked)]
unsafe extern "C" fn task_entry() -> ! {
    core::arch::naked_asm!(
        "push r12",             // align: pass fn ptr as first arg via register ABI
        "mov rdi, r12",
        "call {run}",
        "call {finish}",
        "1: hlt",
        "jmp 1b",
        run = sym task_run,
        finish = sym task_finish_current,
    );
}

extern "C" fn task_run(f: fn()) {
    // New tasks inherit IF=0 from the cli'd switch; re-establish the
    // tasks-run-interruptible invariant before user code.
    unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
    f();
}

/// Naked entry for vector 32.
#[unsafe(naked)]
unsafe extern "C" fn timer_isr() -> ! {
    core::arch::naked_asm!(
        // No error code; CPU pushed [rip][cs][rflags]. M3: count ticks and
        // EOI, then iretq — preemption is exercised cooperatively for now.
        "call {body}",
        "add rsp, 24",        // discard CPU frame (rip, cs, rflags)
        "iretq",
        body = sym timer_tick_count,
    );
}

extern "C" fn timer_tick_count() {
    TICKS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
}

pub static TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Set while any task is inside a scheduler-critical section (holding SCHED
/// or CURRENT_SLOT with interrupts off). The timer ISR checks it: preemption
/// inside a critical section would deadlock on the SCHED lock (the holder is
/// interrupted and cannot release until the ISR returns).
static IN_SCHED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// SMP diagnostic: whether the BSP currently holds the SCHED lock.
pub static SCHED_LOCK_HELD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// SMP diagnostic: the current scheduled task id (0 = none).
pub static CURRENT_TASK_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// RAII marker for scheduler-critical sections.
struct SchedCrit;
impl SchedCrit {
    fn enter() -> SchedCrit {
        IN_SCHED.store(true, core::sync::atomic::Ordering::SeqCst);
        SchedCrit
    }
}
impl Drop for SchedCrit {
    fn drop(&mut self) {
        IN_SCHED.store(false, core::sync::atomic::Ordering::SeqCst);
    }
}

pub fn ticks() -> u64 {
    TICKS.load(core::sync::atomic::Ordering::SeqCst)
}

pub fn current_task_id() -> u64 {
    CURRENT_TASK_ID.load(core::sync::atomic::Ordering::SeqCst)
}

/// Mark another task Finished. The next yield reaps its stack; the caller
/// survives even if the target never runs again.
pub fn kill_task(id: u64) -> bool {
    if id == current_task_id() {
        return false;
    }
    let mut s = SCHED.lock();
    match s.arena.get_mut(&id) {
        Some(t) if t.state != TaskState::Finished => {
            t.state = TaskState::Finished;
            true
        }
        _ => false,
    }
}

/// Called from an exception handler in driver context. Marks the current task
/// Finished and switches away; the trap frame is abandoned with the task's
/// kernel stack, so the handler never returns into the faulting instruction.
pub fn kill_current_task() -> ! {
    let slot = *CURRENT_SLOT.lock();
    if let Some(sid) = slot {
        let mut s = SCHED.lock();
        if let Some(t) = s.arena.get_mut(&sid) {
            t.state = TaskState::Finished;
        }
    }
    sched_yield();
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// Top of the currently running task's kernel stack. The syscall handler
/// switches RSP here (the syscall instruction itself does not change RSP).
pub fn current_stack_top() -> u64 {
    let s = SCHED.lock();
    match s.current.and_then(|id| s.arena.get(&id)) {
        Some(t) => t.stack.as_ptr() as u64 + t.stack.len() as u64,
        None => 0,
    }
}

/// Expose the naked ISR for idt gate registration.
pub fn timer_isr_addr() -> u64 {
    timer_isr as u64
}

extern "C" fn task_finish_current() {
    // Mark current finished, then yield — never returns to this task.
    let slot = *CURRENT_SLOT.lock();
    if let Some(sid) = slot {
        let mut s = SCHED.lock();
        if let Some(t) = s.arena.get_mut(&sid) {
            t.state = TaskState::Finished;
        }
    }
    sched_yield();
}

/// Yield: schedule the next Ready task. Called from tasks and the timer ISR.
pub fn sched_yield() {
    // Critical section covers lock manipulation only; it must END before the
    // switch — a suspended task holding IN_SCHED deadlocks preemption.
    let crit = SchedCrit::enter();
    SCHED_LOCK_HELD.store(true, core::sync::atomic::Ordering::SeqCst);
    let mut s = SCHED.lock();
    let cur = s.current;

    // Pick next: rotate queue; skip Finished (reaping them), prefer others.
    let mut next: Option<SlotId> = None;
    let mut reap: Vec<SlotId> = Vec::new();
    let len = s.queue.len();
    for _ in 0..len {
        let sid = s.queue.remove(0);
        let state = s.arena.get(&sid).map(|t| t.state).unwrap_or(TaskState::Finished);
        match state {
            TaskState::Ready if Some(sid) != cur => {
                next = Some(sid);
                s.queue.push(sid); // goes to the back; front is current-if-running
                break;
            }
            TaskState::Ready => s.queue.push(sid), // current demoted below
            TaskState::Finished if Some(sid) == cur => {
                // A task killed from an exception context is Finished while
                // still current. Keep its slot until after the switch so
                // switch_to can save the abandoned trap-frame stack pointer.
                s.queue.push(sid)
            }
            TaskState::Finished => reap.push(sid),
            TaskState::Running => s.queue.push(sid), // keep current in queue
        }
    }
    for sid in reap {
        s.arena.remove(&sid);
    }

    match (cur, next) {
        (Some(cs), Some(ns)) if cs != ns => {
            // Extract raw pointers before dropping the lock: both tasks stay
            // alive in the arena, so the pointers remain valid across the
            // switch (single-core: no concurrent access during switch).
            let (prev_ptr, next_ptr) = unsafe {
                let a = &mut s.arena;
                let p: &mut Task = a.get_mut(&cs).unwrap();
                if p.state == TaskState::Running {
                    p.state = TaskState::Ready;
                }
                let pp = &mut *p as *mut Task;
                let n: &mut Task = a.get_mut(&ns).unwrap();
                n.state = TaskState::Running;
                set_active_stack(n);
                let np = &mut *n as *mut Task;
                (pp, np)
            };
            *CURRENT_SLOT.lock() = Some(ns);
            s.current = Some(ns);
            CURRENT_TASK_ID.store(ns, core::sync::atomic::Ordering::SeqCst);
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            // Mask interrupts FIRST (a tick between IN_SCHED=false and the
            // switch would preempt us mid-yield and double-switch), then
            // clear IN_SCHED, then switch.
            unsafe { asm!("cli", options(nomem, nostack, preserves_flags)) };
            drop(crit); // IN_SCHED=false before suspension, IF already off
            unsafe { switch_to(prev_ptr, next_ptr) };
            // Resumed (cooperatively switched back): tasks always run with
            // IF=1 outside ISRs — re-enable. (ISR-resumed tasks reach this
            // line only via cooperative yields made from ISR context, which
            // the current design does not perform.)
            unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
        }
        (Some(cs), None) => {
            // All other tasks are gone. A live caller must keep running; only
            // a Finished current task (killed from an exception) may idle.
            let live = s
                .arena
                .get(&cs)
                .map(|t| t.state != TaskState::Finished)
                .unwrap_or(false);
            if live {
                if let Some(t) = s.arena.get_mut(&cs) {
                    t.state = TaskState::Running;
                }
                drop(s);
                SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
                drop(crit);
                return;
            }
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            unsafe { asm!("sti; hlt", options(nomem, nostack)) };
        }
        (None, Some(ns)) => {
            // Should not happen after sched_start(); fall back to it anyway.
            let next_ptr = unsafe {
                let n: &mut Task = s.arena.get_mut(&ns).unwrap();
                n.state = TaskState::Running;
                set_active_stack(n);
                &mut *n as *mut Task
            };
            *CURRENT_SLOT.lock() = Some(ns);
            s.current = Some(ns);
            CURRENT_TASK_ID.store(ns, core::sync::atomic::Ordering::SeqCst);
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            drop(crit);
            unsafe { switch_to_boot(next_ptr) };
        }
        _ => {
            // Nothing else ready: drop the lock and idle briefly.
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            unsafe { asm!("sti; hlt", options(nomem, nostack)) };
        }
    }
}

/// Timer-tick preemption: called from the timer ISR (interrupts off) with a
/// pointer to the full trapframe on the current task's kernel stack. Chooses
/// the next Ready task and switch_to's to it. When THIS task is eventually
/// resumed, control returns here and the ISR pops the trapframe + irets.
pub fn preempt_tick(_frame: *const crate::preempt::TrapFrame) {
    // Preempting inside a scheduler-critical section would deadlock on the
    // SCHED lock; the interrupted task finishes its scheduling operation and
    // cooperatively yields, so skip this tick.
    if IN_SCHED.load(core::sync::atomic::Ordering::SeqCst) {
        return;
    }
    SCHED_LOCK_HELD.store(true, core::sync::atomic::Ordering::SeqCst);
    let mut s = SCHED.lock();
    let cur = match s.current {
        Some(c) => c,
        None => {
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            return; // no current task: nothing to preempt
        }
    };
    crate::preempt::TIMER_TICKS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
    if let Some(t) = s.arena.get_mut(&cur) {
        t.ticks += 1;
    }

    // Pick the next Ready task (round-robin over the queue, skipping cur).
    // Tasks marked Running in the queue are preempted-but-resumable: eligible
    // targets. The current task is demoted to Ready below.
    let mut next: Option<SlotId> = None;
    let len = s.queue.len();
    let mut reap: Vec<SlotId> = Vec::new();
    for _ in 0..len {
        let sid = s.queue.remove(0);
        let state = s.arena.get(&sid).map(|t| t.state).unwrap_or(TaskState::Finished);
        match state {
            TaskState::Ready => {
                next = Some(sid);
                s.queue.push(sid);
                break;
            }
            TaskState::Running if sid != cur => {
                next = Some(sid);
                s.queue.push(sid);
                break;
            }
            TaskState::Finished if sid == cur => {
                // Keep a Finished current slot until after the switch, as
                // sched_yield does; reaping it here would free the live stack.
                s.queue.push(sid)
            }
            TaskState::Finished => reap.push(sid),
            TaskState::Running => s.queue.push(sid), // cur: keep in rotation
        }
    }
    for sid in reap {
        s.arena.remove(&sid);
    }

    // Demote the interrupted task (it becomes schedulable again later).
    if let Some(t) = s.arena.get_mut(&cur) {
        if t.state == TaskState::Running {
            t.state = TaskState::Ready;
        }
    }

    let ns = match next {
        Some(n) if n != cur && s.arena.contains_key(&n) => n,
        _ => {
            // Nobody else: restore cur to Running and return to the ISR tail.
            if let Some(t) = s.arena.get_mut(&cur) {
                t.state = TaskState::Running;
            }
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            return;
        }
    };
    if !s.arena.contains_key(&cur) {
        // Defensive: a current slot reaped elsewhere must not be unwrapped.
        s.current = None;
        *CURRENT_SLOT.lock() = None;
        CURRENT_TASK_ID.store(0, core::sync::atomic::Ordering::SeqCst);
        SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
        return;
    }

    let (prev_ptr, next_ptr) = unsafe {
        let a = &mut s.arena;
        let n: &mut Task = a.get_mut(&ns).unwrap();
        n.state = TaskState::Running;
        set_active_stack(n);
        let np = &mut *n as *mut Task;
        let p: &mut Task = a.get_mut(&cur).unwrap();
        let pp = &mut *p as *mut Task;
        (pp, np)
    };
    *CURRENT_SLOT.lock() = Some(ns);
    s.current = Some(ns);
    CURRENT_TASK_ID.store(ns, core::sync::atomic::Ordering::SeqCst);
    drop(s);
    SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
    // IF is already off (ISR context). Switch away; when THIS task is
    // resumed, we land here still in ISR context (IF off) and return to the
    // stub's pops + iretq, which restores the interrupted rflags.
    unsafe { switch_to(prev_ptr, next_ptr) };
}

/// Start the scheduler: switches from the boot context into the first Ready
/// task and never returns (boot's context is parked in a dummy slot).
/// Must be called exactly once; all later sched_yield calls happen on task
/// stacks, so the (Some,Some) switch path is always genuine.
pub fn sched_start() -> ! {
    let mut s = SCHED.lock();
    let ns = match s.queue.first().copied() {
        Some(id) => id,
        None => {
            drop(s);
            loop {
                unsafe { asm!("cli; hlt", options(nomem, nostack)) };
            }
        }
    };
    // The boot frame (current, if any) is abandoned: mark it Finished so the
    // preempt scan never picks it (its stack holds a dead sched_start frame).
    if let Some(old) = s.current {
        if let Some(t) = s.arena.get_mut(&old) {
            t.state = TaskState::Finished;
        }
    }
    let next_ptr = unsafe {
        let n: &mut Task = s.arena.get_mut(&ns).unwrap();
        n.state = TaskState::Running;
        set_active_stack(n);
        &mut *n as *mut Task
    };
    *CURRENT_SLOT.lock() = Some(ns);
    s.current = Some(ns);
    CURRENT_TASK_ID.store(ns, core::sync::atomic::Ordering::SeqCst);
    drop(s);
    SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
    unsafe { switch_to_boot(next_ptr) };
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// First switch from boot: never returns to the boot context. The boot stack
/// serves as `prev` (saved but never resumed) — simple and honest.
unsafe fn switch_to_boot(next: *mut Task) {
    // boot-saved registers land on the current (boot) stack; boot's rsp value
    // is written into DUMMY_PREV but no one ever loads it again.
    static mut DUMMY_PREV: [u64; 8] = [0; 8];
    switch_to(core::ptr::addr_of_mut!(DUMMY_PREV).cast::<Task>(), next);
}
