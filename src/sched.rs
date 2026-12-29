//! Tasks, kernel stacks, context switching, and per-CPU round-robin scheduling.
//!
//! Every task lives in an arena (`BTreeMap<SlotId, Box<Task>>`). Each CPU has
//! its own FIFO run queue (`queues[cpu]`) holding SlotIds; the running task
//! stays in its CPU's queue marked Running. `spawn_any` places a task on the
//! least-loaded online CPU; idle CPUs steal Ready `CPU_ANY` tasks from other
//! queues. Default `spawn` pins to BSP (CPU 0) so single-CPU tests and user
//! process transitions stay deterministic.
//!
//! Preemption: the BSP LAPIC timer vector 32 force-yields via `preempt_tick`.
//! APs run cooperatively (no AP timer); each AP runs an idle task that yields
//! repeatedly and picks up any `spawn_any` task placed on or stolen into its
//! queue.

use core::arch::asm;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use crate::spin::Mutex;
use crate::smp;

pub const KERNEL_STACK_SIZE: usize = 32 * 1024;
pub const MAX_CPUS: usize = 32;
/// Affinity value meaning "any online CPU".
pub const CPU_ANY: u32 = u32::MAX;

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
    pub affinity: u32,
}

// Compile-time guards for the assembly contract: rsp at 8, pml4 at 16.
const _: () = assert!(core::mem::offset_of!(Task, rsp) == 8);
const _: () = assert!(core::mem::offset_of!(Task, pml4) == 16);

type SlotId = u64;

fn cpu_index() -> usize {
    let c = smp::cpu_id() as usize;
    if c < MAX_CPUS { c } else { 0 }
}

/// Point syscall kernel stack / TSS.RSP0 at the task being switched to.
fn set_active_stack(cpu: usize, t: &Task) {
    let top = t.stack.as_ptr() as u64 + t.stack.len() as u64;
    unsafe {
        smp::set_kernel_rsp(top);
        if cpu == 0 {
            crate::gdt::set_rsp0(top);
        }
    }
    smp::set_current_task(t.id);
}

struct SchedState {
    arena: BTreeMap<SlotId, Box<Task>>,
    queues: [Vec<SlotId>; MAX_CPUS],
    current: [Option<SlotId>; MAX_CPUS],
    next_id: u64,
    rr: usize,
}

static SCHED: Mutex<SchedState> = Mutex::new(SchedState {
    arena: BTreeMap::new(),
    queues: [const { Vec::new() }; MAX_CPUS],
    current: [None; MAX_CPUS],
    next_id: 1,
    rr: 0,
});

/// Diagnostic: whether a CPU currently holds the SCHED lock.
pub static SCHED_LOCK_HELD: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

fn insert_task(s: &mut SchedState, t: Box<Task>) -> u64 {
    let id = t.id;
    let online = smp::CPUS_ONLINE.load(core::sync::atomic::Ordering::SeqCst).clamp(1, MAX_CPUS as u32) as usize;
    let home = if t.affinity == CPU_ANY {
        let start = s.rr % online;
        let mut best = start;
        let mut best_len = usize::MAX;
        for off in 0..online {
            let c = (start + off) % online;
            let l = s.queues[c].len();
            if l < best_len {
                best = c;
                best_len = l;
            }
        }
        s.rr = (best + 1) % online;
        best
    } else {
        let c = t.affinity as usize;
        if c < online { c } else { 0 }
    };
    s.arena.insert(id, t);
    s.queues[home].push(id);
    id
}

/// Default spawn: pinned to BSP (CPU 0) for deterministic single-CPU tests and
/// user/process transitions.
pub fn spawn(f: fn()) -> u64 {
    let mut s = SCHED.lock();
    let id = s.next_id;
    s.next_id += 1;
    let t = Task::spawn(id, f, crate::paging::current_pml4(), 0);
    insert_task(&mut s, t)
}

/// Spawn a task that may run on any online CPU (placed on the least-loaded).
pub fn spawn_any(f: fn()) -> u64 {
    let mut s = SCHED.lock();
    let id = s.next_id;
    s.next_id += 1;
    let t = Task::spawn(id, f, crate::paging::current_pml4(), CPU_ANY);
    insert_task(&mut s, t)
}

/// Spawn a task with an explicit top-level page table (BSP affinity).
pub fn spawn_with_pml4(f: fn(), pml4: u64) -> u64 {
    let mut s = SCHED.lock();
    let id = s.next_id;
    s.next_id += 1;
    let t = Task::spawn(id, f, pml4, 0);
    insert_task(&mut s, t)
}

/// Spawn a task taking one u64 argument, on the current PML4 (BSP affinity).
pub fn spawn_with_arg(f: fn(u64), arg: u64) -> u64 {
    spawn_with_arg_pml4(f, arg, crate::paging::current_pml4())
}

/// Spawn a task taking one u64 argument, with an explicit PML4 (BSP affinity).
pub fn spawn_with_arg_pml4(f: fn(u64), arg: u64, pml4: u64) -> u64 {
    let mut s = SCHED.lock();
    let id = s.next_id;
    s.next_id += 1;
    let t = Task::spawn_arg(id, f, arg, pml4, 0);
    insert_task(&mut s, t)
}

/// Spawn a task taking one u64 argument, runnable on any online CPU.
pub fn spawn_with_arg_any(f: fn(u64), arg: u64) -> u64 {
    let mut s = SCHED.lock();
    let id = s.next_id;
    s.next_id += 1;
    let t = Task::spawn_arg(id, f, arg, crate::paging::current_pml4(), CPU_ANY);
    insert_task(&mut s, t)
}

impl Task {
    /// Build a fresh kernel stack matching task_switch.s's saved-register
    /// image, so the first switch_to rets into task_entry with the fn
    /// pointer in R12 (switch_to pops r12 from the image).
    fn spawn(id: u64, f: fn(), pml4: u64, affinity: u32) -> Box<Task> {
        let mut stack = alloc::vec![0u8; KERNEL_STACK_SIZE].into_boxed_slice();
        let top = stack.as_mut_ptr() as u64 + KERNEL_STACK_SIZE as u64;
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
            entry.write_volatile(task_entry as u64);
        }
        Box::new(Task {
            id,
            rsp: (entry as u64) - 48,
            pml4,
            state: TaskState::Ready,
            stack,
            ticks: 0,
            affinity,
        })
    }

    /// Same as `spawn` but carries one argument in r13 for task_entry_arg.
    fn spawn_arg(id: u64, f: fn(u64), arg: u64, pml4: u64, affinity: u32) -> Box<Task> {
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
            affinity,
        })
    }
}

#[unsafe(naked)]
unsafe extern "C" fn task_entry() -> ! {
    core::arch::naked_asm!(
        "push r12",
        "mov rdi, r12",
        "call {run}",
        "call {finish}",
        "1: hlt",
        "jmp 1b",
        run = sym task_run,
        finish = sym task_finish_current,
    );
}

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

extern "C" fn task_run(f: fn()) {
    unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
    f();
}

extern "C" fn task_run_arg(f: fn(u64), arg: u64) {
    unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
    f(arg);
}

/// Legacy vector-32 timer ISR (preempt.rs timer_stub is the active one).
#[unsafe(naked)]
unsafe extern "C" fn timer_isr() -> ! {
    core::arch::naked_asm!(
        "call {body}",
        "add rsp, 24",
        "iretq",
        body = sym timer_tick_count,
    );
}

extern "C" fn timer_tick_count() {
    TICKS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
}

pub static TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// RAII marker for scheduler-critical sections, stored per-CPU.
struct SchedCrit;
impl SchedCrit {
    fn enter() -> SchedCrit {
        smp::set_in_sched(true);
        SchedCrit
    }
}
impl Drop for SchedCrit {
    fn drop(&mut self) {
        smp::set_in_sched(false);
    }
}

pub fn ticks() -> u64 {
    TICKS.load(core::sync::atomic::Ordering::SeqCst)
}

pub fn current_task_id() -> u64 {
    smp::current_task()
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
    let sid = smp::current_task();
    if sid != 0 {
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

/// Top of the currently running task's kernel stack.
pub fn current_stack_top() -> u64 {
    let cpu = cpu_index();
    let s = SCHED.lock();
    match s.current[cpu].and_then(|id| s.arena.get(&id)) {
        Some(t) => t.stack.as_ptr() as u64 + t.stack.len() as u64,
        None => 0,
    }
}

/// Expose the naked ISR for idt gate registration.
pub fn timer_isr_addr() -> u64 {
    timer_isr as u64
}

extern "C" fn task_finish_current() {
    let sid = smp::current_task();
    if sid != 0 {
        let mut s = SCHED.lock();
        if let Some(t) = s.arena.get_mut(&sid) {
            t.state = TaskState::Finished;
        }
    }
    sched_yield();
}

/// Pick the next runnable task for `cpu`: rotate its own queue, reaping stale
/// Finished entries; if nothing is runnable and `steal` is set, move one Ready
/// `CPU_ANY` (or CPU-affine to `cpu`) task from another CPU queue.
fn take_next(s: &mut SchedState, cpu: usize, cur: Option<SlotId>, steal: bool) -> Option<SlotId> {
    let mut reap: Vec<SlotId> = Vec::new();
    let mut next = None;
    let len = s.queues[cpu].len();
    for _ in 0..len {
        let sid = s.queues[cpu].remove(0);
        let state = s.arena.get(&sid).map(|t| t.state).unwrap_or(TaskState::Finished);
        match state {
            TaskState::Ready if Some(sid) != cur => {
                s.queues[cpu].push(sid);
                next = Some(sid);
                break;
            }
            TaskState::Ready => s.queues[cpu].push(sid),
            TaskState::Finished if Some(sid) == cur => s.queues[cpu].push(sid),
            TaskState::Finished => reap.push(sid),
            TaskState::Running => s.queues[cpu].push(sid),
        }
    }
    if next.is_none() && steal {
        let online = smp::CPUS_ONLINE.load(core::sync::atomic::Ordering::SeqCst).clamp(1, MAX_CPUS as u32) as usize;
        'outer: for c in 0..online {
            if c == cpu {
                continue;
            }
            let mut found: Option<(usize, SlotId)> = None;
            for (i, sid) in s.queues[c].iter().enumerate() {
                if let Some(t) = s.arena.get(sid) {
                    if t.state == TaskState::Ready
                        && (t.affinity == CPU_ANY || t.affinity == cpu as u32)
                    {
                        found = Some((i, *sid));
                        break;
                    }
                }
            }
            if let Some((i, sid)) = found {
                s.queues[c].remove(i);
                s.queues[cpu].push(sid);
                next = Some(sid);
                break 'outer;
            }
        }
    }
    for sid in reap {
        s.arena.remove(&sid);
    }
    next
}

/// Yield: schedule the next Ready task on this CPU. Called from tasks.
pub fn sched_yield() {
    let cpu = cpu_index();
    // Critical section covers lock manipulation only; it must END before the
    // switch — a suspended task holding in_sched deadlocks preemption.
    let crit = SchedCrit::enter();
    SCHED_LOCK_HELD.store(true, core::sync::atomic::Ordering::SeqCst);
    let mut s = SCHED.lock();
    let cur = s.current[cpu];
    let next = take_next(&mut s, cpu, cur, true);

    match (cur, next) {
        (Some(cs), Some(ns)) if cs != ns => {
            let (prev_ptr, next_ptr) = unsafe {
                let a = &mut s.arena;
                let p: &mut Task = a.get_mut(&cs).unwrap();
                if p.state == TaskState::Running {
                    p.state = TaskState::Ready;
                }
                let pp = &mut *p as *mut Task;
                let n: &mut Task = a.get_mut(&ns).unwrap();
                n.state = TaskState::Running;
                set_active_stack(cpu, n);
                let np = &mut *n as *mut Task;
                (pp, np)
            };
            s.current[cpu] = Some(ns);
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            unsafe { asm!("cli", options(nomem, nostack, preserves_flags)) };
            drop(crit);
            unsafe { switch_to(prev_ptr, next_ptr); }
            unsafe { asm!("sti", options(nomem, nostack, preserves_flags)); }
        }
        (Some(cs), None) => {
            let live = s
                .arena
                .get(&cs)
                .map(|t| t.state != TaskState::Finished)
                .unwrap_or(false);
            if live {
                if let Some(t) = s.arena.get_mut(&cs) {
                    if t.state == TaskState::Ready {
                        t.state = TaskState::Running;
                    }
                }
                drop(s);
                SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
                drop(crit);
                return;
            }
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            unsafe { asm!("sti; hlt", options(nomem, nostack)) };
            drop(crit);
        }
        (None, Some(ns)) => {
            let next_ptr = unsafe {
                let n: &mut Task = s.arena.get_mut(&ns).unwrap();
                n.state = TaskState::Running;
                set_active_stack(cpu, n);
                &mut *n as *mut Task
            };
            s.current[cpu] = Some(ns);
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            drop(crit);
            unsafe { switch_to_boot(next_ptr) };
        }
        _ => {
            drop(s);
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            drop(crit);
        }
    }
}

/// Timer-tick preemption: called from the timer ISR on the BSP with a pointer
/// to the full trapframe on the current task's kernel stack.
pub fn preempt_tick(_frame: *const crate::preempt::TrapFrame) {
    if smp::in_sched() {
        return;
    }
    let cpu = cpu_index();
    SCHED_LOCK_HELD.store(true, core::sync::atomic::Ordering::SeqCst);
    let mut s = SCHED.lock();
    let cur = match s.current[cpu] {
        Some(c) => c,
        None => {
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            return;
        }
    };
    crate::preempt::TIMER_TICKS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
    if let Some(t) = s.arena.get_mut(&cur) {
        t.ticks += 1;
    }
    let next = take_next(&mut s, cpu, Some(cur), true);
    if let Some(t) = s.arena.get_mut(&cur) {
        if t.state == TaskState::Running {
            t.state = TaskState::Ready;
        }
    }
    let ns = match next {
        Some(n) if n != cur && s.arena.contains_key(&n) => n,
        _ => {
            if let Some(t) = s.arena.get_mut(&cur) {
                if t.state == TaskState::Ready {
                    t.state = TaskState::Running;
                }
            }
            SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
            return;
        }
    };
    if !s.arena.contains_key(&cur) {
        s.current[cpu] = None;
        smp::set_current_task(0);
        SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
        return;
    }
    let (prev_ptr, next_ptr) = unsafe {
        let a = &mut s.arena;
        let n: &mut Task = a.get_mut(&ns).unwrap();
        n.state = TaskState::Running;
        set_active_stack(cpu, n);
        let np = &mut *n as *mut Task;
        let p: &mut Task = a.get_mut(&cur).unwrap();
        let pp = &mut *p as *mut Task;
        (pp, np)
    };
    s.current[cpu] = Some(ns);
    drop(s);
    SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
    unsafe { switch_to(prev_ptr, next_ptr); }
}

/// Start the BSP scheduler: switch from the boot context into the first task
/// on CPU 0's queue and never return.
pub fn sched_start() -> ! {
    let cpu = cpu_index();
    let mut s = SCHED.lock();
    let ns = match s.queues[cpu].first().copied() {
        Some(id) => id,
        None => {
            drop(s);
            loop {
                unsafe { asm!("cli; hlt", options(nomem, nostack)) };
            }
        }
    };
    if let Some(old) = s.current[cpu] {
        if let Some(t) = s.arena.get_mut(&old) {
            t.state = TaskState::Finished;
        }
    }
    let next_ptr = unsafe {
        let n: &mut Task = s.arena.get_mut(&ns).unwrap();
        n.state = TaskState::Running;
        set_active_stack(cpu, n);
        &mut *n as *mut Task
    };
    s.current[cpu] = Some(ns);
    drop(s);
    SCHED_LOCK_HELD.store(false, core::sync::atomic::Ordering::SeqCst);
    unsafe { switch_to_boot(next_ptr) };
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

fn ap_idle() {
    loop {
        for _ in 0..64 {
            core::hint::spin_loop();
        }
        sched_yield();
    }
}

/// Entry point for secondary CPUs: create this CPU's idle task and switch to it.
pub fn ap_start() -> ! {
    let cpu = cpu_index();
    let next_ptr = {
        let mut s = SCHED.lock();
        let id = s.next_id;
        s.next_id += 1;
        let t = Task::spawn(id, ap_idle, crate::paging::current_pml4(), cpu as u32);
        s.arena.insert(id, t);
        s.queues[cpu].push(id);
        let n = s.arena.get_mut(&id).unwrap();
        n.state = TaskState::Running;
        set_active_stack(cpu, n);
        let ptr = &mut **n as *mut Task;
        s.current[cpu] = Some(id);
        ptr
    };
    unsafe { switch_to_dummy(cpu, next_ptr) };
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// First switch from boot: never returns to the boot context. The boot stack
/// serves as `prev` (saved but never resumed) — simple and honest.
unsafe fn switch_to_boot(next: *mut Task) {
    static mut DUMMY_PREV: [u64; 8] = [0; 8];
    switch_to(core::ptr::addr_of_mut!(DUMMY_PREV).cast::<Task>(), next);
}

unsafe fn switch_to_dummy(cpu: usize, next: *mut Task) {
    static mut DUMMY: [[u64; 8]; MAX_CPUS] = [[0; 8]; MAX_CPUS];
    let base = core::ptr::addr_of_mut!(DUMMY) as *mut [u64; 8];
    let prev = base.add(cpu).cast::<Task>();
    switch_to(prev, next);
}
