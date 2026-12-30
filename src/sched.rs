//! Tasks, kernel stacks, context switching, and per-CPU round-robin scheduling.
//!
//! Each CPU owns a `Mutex<CpuSched>` (`CPUS[cpu]`) holding its FIFO run queue
//! and running task (`Arc<Task>`). There is no global scheduler lock: the hot
//! path (yield/tick) locks only the local CPU, and idle CPUs steal Ready
//! `CPU_ANY` tasks by locking one victim queue at a time.
//!
//! Switch handoff: `pending_prev` holds the task that just switched away until
//! the newly resumed task calls `finish_handoff()` (from `task_entry` or right
//! after `switch_to` returns). Only then is the previous task's saved `rsp`
//! valid and the task pushed back to the queue as Ready — so a remote CPU can
//! never steal a task whose context is still in flight.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use alloc::boxed::Box;
use alloc::sync::Arc;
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

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskState {
    Ready = 0,
    Running = 1,
    Finished = 2,
}

/// repr(C): task_switch.s hard-codes the rsp field at offset 8; Rust field
/// reordering would silently break the context switch.
#[repr(C)]
pub struct Task {
    pub id: u64,
    pub rsp: u64,
    pub pml4: u64,
    state: AtomicU8,
    pub stack: Box<[u8]>,
    ticks: AtomicU64,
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

fn online_cpus() -> usize {
    smp::CPUS_ONLINE.load(Ordering::SeqCst).clamp(1, MAX_CPUS as u32) as usize
}

impl Task {
    fn state(&self) -> TaskState {
        match self.state.load(Ordering::Acquire) {
            0 => TaskState::Ready,
            1 => TaskState::Running,
            _ => TaskState::Finished,
        }
    }
    fn set_state(&self, s: TaskState) {
        self.state.store(s as u8, Ordering::Release);
    }
    fn stack_top(&self) -> u64 {
        self.stack.as_ptr() as u64 + self.stack.len() as u64
    }
}

fn task_raw(t: &Arc<Task>) -> *mut Task {
    Arc::as_ptr(t) as *mut Task
}

/// Point syscall kernel stack and TSS.RSP0 at the task being switched to.
fn set_active_stack(cpu: usize, t: &Task) {
    let top = t.stack_top();
    unsafe {
        smp::set_kernel_rsp(top);
        if cpu == 0 {
            crate::gdt::set_rsp0(top);
        }
    }
    smp::set_current_task(t.id);
}

struct CpuSched {
    queue: Vec<Arc<Task>>,
    current: Option<Arc<Task>>,
    /// Previous task of the latest switch on this CPU; finalized only after
    /// the switch has saved its context.
    pending_prev: Option<Arc<Task>>,
}

impl CpuSched {
    const fn new() -> CpuSched {
        CpuSched { queue: Vec::new(), current: None, pending_prev: None }
    }
    fn take_ready(&mut self) -> Option<Arc<Task>> {
        let mut i = 0;
        while i < self.queue.len() {
            if self.queue[i].state() == TaskState::Ready {
                return Some(self.queue.remove(i));
            }
            self.queue.remove(i);
        }
        None
    }
}

static CPUS: [Mutex<CpuSched>; MAX_CPUS] =
    [const { Mutex::new(CpuSched::new()) }; MAX_CPUS];
static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(1);
static SPAWN_RR: AtomicUsize = AtomicUsize::new(0);

/// Push a newly built task onto its home CPU's queue.
fn push_task(t: Arc<Task>) -> SlotId {
    let id = t.id;
    let online = online_cpus();
    let home = if t.affinity == CPU_ANY {
        let start = SPAWN_RR.load(Ordering::Relaxed) % online;
        let mut best = start;
        let mut best_len = usize::MAX;
        for off in 0..online {
            let c = (start + off) % online;
            let l = CPUS[c].lock().queue.len();
            if l < best_len {
                best = c;
                best_len = l;
            }
        }
        SPAWN_RR.store((best + 1) % online, Ordering::Relaxed);
        best
    } else {
        let c = t.affinity as usize;
        if c < online { c } else { 0 }
    };
    CPUS[home].lock().queue.push(t);
    id
}

fn next_id() -> SlotId {
    NEXT_TASK_ID.fetch_add(1, Ordering::SeqCst)
}

/// Default spawn: pinned to BSP (CPU 0) for deterministic single-CPU tests and
/// user/process transitions.
pub fn spawn(f: fn()) -> u64 {
    push_task(Task::spawn(next_id(), f, crate::paging::current_pml4(), 0))
}

/// Spawn a task that may run on any online CPU (placed on the least-loaded).
pub fn spawn_any(f: fn()) -> u64 {
    push_task(Task::spawn(next_id(), f, crate::paging::current_pml4(), CPU_ANY))
}

/// Spawn a task with an explicit top-level page table (BSP affinity).
pub fn spawn_with_pml4(f: fn(), pml4: u64) -> u64 {
    push_task(Task::spawn(next_id(), f, pml4, 0))
}

/// Spawn a task taking one u64 argument, on the current PML4 (BSP affinity).
pub fn spawn_with_arg(f: fn(u64), arg: u64) -> u64 {
    spawn_with_arg_pml4(f, arg, crate::paging::current_pml4())
}

/// Spawn a task taking one u64 argument, with an explicit PML4 (BSP affinity).
pub fn spawn_with_arg_pml4(f: fn(u64), arg: u64, pml4: u64) -> u64 {
    push_task(Task::spawn_arg(next_id(), f, arg, pml4, 0))
}

/// Spawn a task taking one u64 argument, runnable on any online CPU.
pub fn spawn_with_arg_any(f: fn(u64), arg: u64) -> u64 {
    push_task(Task::spawn_arg(next_id(), f, arg, crate::paging::current_pml4(), CPU_ANY))
}

/// Spawn a task pinned to an explicit CPU affinity (`CPU_ANY` allowed).
pub fn spawn_with_affinity(f: fn(), affinity: u32) -> u64 {
    push_task(Task::spawn(next_id(), f, crate::paging::current_pml4(), affinity))
}

impl Task {
    /// Build a fresh kernel stack matching task_switch.s's saved-register
    /// image, so the first switch_to rets into task_entry with the fn
    /// pointer in R12 (switch_to pops r12 from the image).
    fn spawn(id: u64, f: fn(), pml4: u64, affinity: u32) -> Arc<Task> {
        let mut stack = alloc::vec![0u8; KERNEL_STACK_SIZE].into_boxed_slice();
        let top = stack.as_mut_ptr() as u64 + KERNEL_STACK_SIZE as u64;
        let entry = ((top - 8) & !0xF) as *mut u64;
        unsafe {
            let slot = |off: u64| ((entry as u64) - off) as *mut u64;
            slot(48).write_volatile(f as u64);  // r12 <- fn ptr
            slot(40).write_volatile(0);         // r13
            slot(32).write_volatile(0);         // r14
            slot(24).write_volatile(0);         // r15
            slot(16).write_volatile(0);         // rbp
            slot(8).write_volatile(0);          // rbx
            entry.write_volatile(task_entry as u64);
        }
        Arc::new(Task {
            id,
            rsp: (entry as u64) - 48,
            pml4,
            state: AtomicU8::new(TaskState::Ready as u8),
            stack,
            ticks: AtomicU64::new(0),
            affinity,
        })
    }

    /// Same as `spawn` but carries one argument in r13 for task_entry_arg.
    fn spawn_arg(id: u64, f: fn(u64), arg: u64, pml4: u64, affinity: u32) -> Arc<Task> {
        let mut stack = alloc::vec![0u8; KERNEL_STACK_SIZE].into_boxed_slice();
        let top = stack.as_mut_ptr() as u64 + KERNEL_STACK_SIZE as u64;
        let entry = ((top - 8) & !0xF) as *mut u64;
        unsafe {
            let slot = |off: u64| ((entry as u64) - off) as *mut u64;
            slot(48).write_volatile(f as u64); // r12 <- fn ptr
            slot(40).write_volatile(arg);      // r13 <- argument
            slot(32).write_volatile(0);
            slot(24).write_volatile(0);
            slot(16).write_volatile(0);
            slot(8).write_volatile(0);
            entry.write_volatile(task_entry_arg as u64);
        }
        Arc::new(Task {
            id,
            rsp: (entry as u64) - 48,
            pml4,
            state: AtomicU8::new(TaskState::Ready as u8),
            stack,
            ticks: AtomicU64::new(0),
            affinity,
        })
    }
}

/// Finish a context switch on `cpu`: the previous task's context is now saved,
/// so a live previous task becomes Ready and joins the queue; a Finished one
/// is dropped (its stack is no longer in use).
fn finish_handoff(cpu: usize) {
    let dead = {
        let mut c = CPUS[cpu].lock();
        match c.pending_prev.take() {
            Some(p) => {
                if p.state() == TaskState::Running {
                    p.set_state(TaskState::Ready);
                    c.queue.push(p);
                    None
                } else {
                    Some(p)
                }
            }
            None => None,
        }
    };
    drop(dead);
}

extern "C" fn sched_after_switch() {
    finish_handoff(cpu_index());
}

#[unsafe(naked)]
unsafe extern "C" fn task_entry() -> ! {
    core::arch::naked_asm!(
        "push r12",
        "call {after}",
        "mov rdi, r12",
        "call {run}",
        "call {finish}",
        "1: hlt",
        "jmp 1b",
        after = sym sched_after_switch,
        run = sym task_run,
        finish = sym task_finish_current,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn task_entry_arg() -> ! {
    core::arch::naked_asm!(
        "push r12",
        "call {after}",
        "mov rdi, r12",
        "mov rsi, r13",
        "call {run}",
        "call {finish}",
        "1: hlt",
        "jmp 1b",
        after = sym sched_after_switch,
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
    TICKS.fetch_add(1, Ordering::SeqCst);
}

pub static TICKS: AtomicU64 = AtomicU64::new(0);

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
    TICKS.load(Ordering::SeqCst)
}

pub fn current_task_id() -> u64 {
    smp::current_task()
}

/// Mark another task Finished. Only Ready (queued) tasks can be killed
/// remotely; a task currently running on any CPU is refused.
pub fn kill_task(id: u64) -> bool {
    let online = online_cpus();
    for cpu in 0..online {
        let victim = {
            let mut c = CPUS[cpu].lock();
            if c.current.as_ref().map(|t| t.id) == Some(id) {
                return false;
            }
            match c.queue.iter().position(|t| t.id == id) {
                Some(pos) => Some(c.queue.remove(pos)),
                None => None,
            }
        };
        if victim.is_some() {
            drop(victim);
            return true;
        }
    }
    false
}

/// Called from an exception handler in driver context. Marks the current task
/// Finished and switches away; the trap frame is abandoned with the task's
/// kernel stack, so the handler never returns into the faulting instruction.
pub fn kill_current_task() -> ! {
    let cpu = cpu_index();
    {
        let c = CPUS[cpu].lock();
        if let Some(t) = c.current.as_ref() {
            t.set_state(TaskState::Finished);
        }
    }
    sched_yield();
    loop {
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// Top of the currently running task's kernel stack.
pub fn current_stack_top() -> u64 {
    let c = CPUS[cpu_index()].lock();
    match c.current.as_ref() {
        Some(t) => t.stack_top(),
        None => 0,
    }
}

/// Expose the naked ISR for idt gate registration.
pub fn timer_isr_addr() -> u64 {
    timer_isr as u64
}

extern "C" fn task_finish_current() {
    let cpu = cpu_index();
    {
        let c = CPUS[cpu].lock();
        if let Some(t) = c.current.as_ref() {
            t.set_state(TaskState::Finished);
        }
    }
    sched_yield();
}

/// Try to take one Ready task from a remote queue: tasks with `CPU_ANY`
/// affinity or explicitly affine to `cpu`.
fn steal(cpu: usize) -> Option<Arc<Task>> {
    let online = online_cpus();
    for off in 1..online {
        let c = (cpu + off) % online;
        let mut victim = CPUS[c].lock();
        if let Some(pos) = victim.queue.iter().position(|t| {
            t.state() == TaskState::Ready
                && (t.affinity == CPU_ANY || t.affinity == cpu as u32)
        }) {
            return Some(victim.queue.remove(pos));
        }
    }
    None
}

/// Pick the next Ready task for `cpu`: local queue first, then stealing.
fn select_next(cpu: usize) -> Option<Arc<Task>> {
    if let Some(t) = CPUS[cpu].lock().take_ready() {
        return Some(t);
    }
    steal(cpu)
}

/// Yield: schedule the next Ready task on this CPU. Called from tasks.
pub fn sched_yield() {
    let crit = SchedCrit::enter();
    let cpu = cpu_index();
    let next = select_next(cpu);

    let ns = match next {
        Some(ns) => ns,
        None => {
            let live = {
                let c = CPUS[cpu].lock();
                match c.current.as_ref() {
                    Some(t) => t.state() != TaskState::Finished,
                    None => false,
                }
            };
            drop(crit);
            if live {
                return;
            }
            unsafe { asm!("sti; hlt", options(nomem, nostack)) };
            return;
        }
    };

    let (prev_ptr, next_ptr, had_prev) = {
        let mut c = CPUS[cpu].lock();
        let prev_arc = c.current.replace(ns);
        let next_ptr = {
            let n = c.current.as_ref().unwrap();
            n.set_state(TaskState::Running);
            set_active_stack(cpu, n);
            task_raw(n)
        };
        if let Some(p) = prev_arc {
            let pp = task_raw(&p);
            c.pending_prev = Some(p);
            (pp, next_ptr, true)
        } else {
            (core::ptr::null_mut(), next_ptr, false)
        }
    };
    unsafe { asm!("cli", options(nomem, nostack, preserves_flags)) };
    drop(crit);
    if had_prev {
        unsafe { switch_to(prev_ptr, next_ptr); }
        finish_handoff(cpu_index());
        unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
    } else {
        unsafe { switch_to_boot(next_ptr) };
    }
}

/// Timer-tick preemption: called from the timer ISR on the local CPU with a
/// pointer to the full trapframe on the current task's kernel stack.
pub fn preempt_tick(_frame: *const crate::preempt::TrapFrame) {
    if smp::in_sched() {
        return;
    }
    let cpu = cpu_index();
    crate::preempt::TIMER_TICKS.fetch_add(1, Ordering::SeqCst);
    if cpu < crate::preempt::PER_CPU_TIMER_TICKS.len() {
        crate::preempt::PER_CPU_TIMER_TICKS[cpu].fetch_add(1, Ordering::Relaxed);
    }
    let local = {
        let mut c = CPUS[cpu].lock();
        match c.current.as_ref() {
            Some(t) => {
                t.ticks.fetch_add(1, Ordering::Relaxed);
                c.queue.iter().position(|q| q.state() == TaskState::Ready)
                    .map(|i| c.queue.remove(i))
            }
            None => return,
        }
    };
    let ns = match local {
        Some(t) => t,
        None => match steal(cpu) {
            Some(t) => t,
            None => return,
        },
    };
    let (prev_ptr, next_ptr) = {
        let mut c = CPUS[cpu].lock();
        let prev_arc = match c.current.replace(ns) {
            Some(p) => p,
            None => return,
        };
        let next_ptr = {
            let n = c.current.as_ref().unwrap();
            n.set_state(TaskState::Running);
            set_active_stack(cpu, n);
            task_raw(n)
        };
        let prev_ptr = task_raw(&prev_arc);
        c.pending_prev = Some(prev_arc);
        (prev_ptr, next_ptr)
    };
    unsafe { switch_to(prev_ptr, next_ptr); }
    finish_handoff(cpu_index());
}

/// Start the BSP scheduler: switch from the boot context into the first task
/// on CPU 0's queue and never return.
pub fn sched_start() -> ! {
    let cpu = cpu_index();
    let next_ptr = {
        let mut c = CPUS[cpu].lock();
        let ns = match c.take_ready() {
            Some(t) => t,
            None => {
                drop(c);
                loop {
                    unsafe { asm!("cli; hlt", options(nomem, nostack)) };
                }
            }
        };
        ns.set_state(TaskState::Running);
        set_active_stack(cpu, &ns);
        let ptr = task_raw(&ns);
        c.current = Some(ns);
        ptr
    };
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
        let mut c = CPUS[cpu].lock();
        let idle = Task::spawn(next_id(), ap_idle, crate::paging::current_pml4(), cpu as u32);
        idle.set_state(TaskState::Running);
        set_active_stack(cpu, &idle);
        let ptr = task_raw(&idle);
        c.current = Some(idle);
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
