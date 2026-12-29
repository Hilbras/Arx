//! Minimal process manager: each process owns a cloned user PML4, user pages,
//! a scheduler task and an exit status. Lifecycle: create -> start -> SYS_EXIT
//! (or SYS_TEST_EXIT for T11) -> wait -> reap.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use crate::paging::{PageManager, PFlags};
use crate::ipc::{Msg, Ring};
use crate::spin::Mutex;
use core::sync::atomic::{AtomicU64, Ordering};

pub const USER_CODE: u64 = 0x40_0000;
pub const USER_STACK: u64 = 0x40_1000;
pub const USER_MSG: u64 = 0x40_3000;
pub const USER_STACK_TOP: u64 = 0x40_2000;
const PAGE: u64 = 0x1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProcState {
    Ready,
    Running,
    Exited,
}

pub struct Process {
    pub pid: u64,
    pub pml4: u64,
    pub state: ProcState,
    pub exit_code: u64,
    pub task_id: u64,
    started: bool,
    code_frame: u64,
    stack_frame: u64,
    msg_frame: u64,
    ipc_to_user: Ring<64>,
    ipc_to_kernel: Ring<64>,
}

static PROCS: Mutex<BTreeMap<u64, Box<Process>>> = Mutex::new(BTreeMap::new());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);

/// Create a process from a user code blob (max one page). Maps code RX,
/// stack/msg RW+NX into a cloned user PML4.
pub fn create(code: &[u8]) -> Option<u64> {
    if code.is_empty() || code.len() > PAGE as usize {
        return None;
    }
    let frames = crate::frame_allocator();
    let core = crate::page_manager();
    let pml4 = core.clone_pml4_for_user()?;
    let mut upm = PageManager::from_pml4(pml4, frames);
    unsafe {
        let code_f = (*frames).alloc_frame()?;
        let stack_f = (*frames).alloc_frame()?;
        let msg_f = (*frames).alloc_frame()?;
        core::ptr::copy_nonoverlapping(code.as_ptr(), code_f as *mut u8, code.len());
        core::ptr::write_bytes(stack_f as *mut u8, 0, PAGE as usize);
        core::ptr::write_bytes(msg_f as *mut u8, 0, PAGE as usize);
        let rx = PFlags::PRESENT | PFlags::USER;
        let rw = PFlags::PRESENT | PFlags::USER | PFlags::WRITABLE | PFlags::NO_EXEC;
        if upm.map_page(USER_CODE, code_f, rx).is_none()
            || upm.map_page(USER_STACK, stack_f, rw).is_none()
            || upm.map_page(USER_MSG, msg_f, rw).is_none()
        {
            return None;
        }
        let pid = NEXT_PID.fetch_add(1, Ordering::SeqCst);
        // Box the value: BTreeMap insertion would otherwise copy the ~2 KiB
        // Process (two 64-entry rings) on the kernel stack and overflow 32 KiB.
        PROCS.lock().insert(
            pid,
            Box::new(Process {
                pid,
                pml4,
                state: ProcState::Ready,
                exit_code: 0,
                task_id: 0,
                started: false,
                code_frame: code_f,
                stack_frame: stack_f,
                msg_frame: msg_f,
                ipc_to_user: Ring::new(),
                ipc_to_kernel: Ring::new(),
            }),
        );
        Some(pid)
    }
}

/// Start a created process as a scheduler task running in its own PML4.
pub fn start(pid: u64) -> bool {
    let pml4 = {
        let mut procs = PROCS.lock();
        match procs.get_mut(&pid) {
            Some(p) if p.state == ProcState::Ready && !p.started => {
                p.started = true;
                p.pml4
            }
            _ => return false,
        }
    };
    crate::sched::spawn_with_arg_pml4(proc_entry, pid, pml4);
    true
}

fn proc_entry(pid: u64) {
    {
        let mut procs = PROCS.lock();
        if let Some(p) = procs.get_mut(&pid) {
            if p.state == ProcState::Ready {
                p.state = ProcState::Running;
                p.task_id = crate::sched::current_task_id();
            }
        }
    }
    unsafe {
        let top = crate::sched::current_stack_top();
        crate::smp::set_kernel_rsp(top);
        crate::gdt::set_rsp0(top);
        crate::syscall::jump_to_user(USER_CODE, USER_STACK_TOP, 0x202);
    }
}

/// Terminate the calling task as a process exit (called by `SYS_EXIT`).
pub fn exit_current(code: u64) -> ! {
    let task = crate::sched::current_task_id();
    {
        let mut procs = PROCS.lock();
        for p in procs.values_mut() {
            if p.task_id == task && p.state == ProcState::Running {
                p.state = ProcState::Exited;
                p.exit_code = code;
                break;
            }
        }
    }
    crate::sched::kill_current_task();
}

/// Yield until the process exits; returns its exit code.
pub fn wait(pid: u64) -> Option<u64> {
    for _ in 0..1_000_000u64 {
        {
            let procs = PROCS.lock();
            match procs.get(&pid) {
                Some(p) if p.state == ProcState::Exited => return Some(p.exit_code),
                Some(_) => {}
                None => return None,
            }
        }
        crate::sched::sched_yield();
    }
    None
}

/// Remove an exited process and reclaim its user data frames and private
/// page-table frames (shared lower tables untouched).
/// Remove an exited process and reclaim its user data frames and private
/// page-table frames (shared lower tables untouched).
pub fn reap(pid: u64) -> bool {
    let proc = {
        let mut procs = PROCS.lock();
        match procs.get(&pid) {
            Some(p) if p.state == ProcState::Exited => procs.remove(&pid),
            _ => None,
        }
    };
    if let Some(p) = proc {
        let frames = crate::frame_allocator();
        unsafe {
            (*frames).free_frame(p.code_frame);
            (*frames).free_frame(p.stack_frame);
            (*frames).free_frame(p.msg_frame);
        }
        let pd_idx = crate::paging::index_for(USER_CODE, 2);
        crate::page_manager().free_user_pml4(p.pml4, pd_idx);
        true
    } else {
        false
    }
}
pub fn state(pid: u64) -> Option<ProcState> {
    PROCS.lock().get(&pid).map(|p| p.state)
}


/// PID of the process whose user task is currently running, if any.
fn current_pid() -> Option<u64> {
    let task = crate::sched::current_task_id();
    let procs = PROCS.lock();
    procs
        .values()
        .find(|p| p.task_id == task && p.state == ProcState::Running)
        .map(|p| p.pid)
}

/// SYS_IPC_SEND for the calling process (per-process ring).
pub fn ipc_send_current(msg: Msg) -> bool {
    let task = crate::sched::current_task_id();
    let mut procs = PROCS.lock();
    match procs.values_mut().find(|p| p.task_id == task && p.state == ProcState::Running) {
        Some(p) => p.ipc_to_kernel.push(msg),
        None => false,
    }
}

/// SYS_IPC_RECV for the calling process (per-process ring).
pub fn ipc_recv_current() -> Option<Msg> {
    let task = crate::sched::current_task_id();
    let procs = PROCS.lock();
    procs
        .values()
        .find(|p| p.task_id == task && p.state == ProcState::Running)
        .and_then(|p| p.ipc_to_user.pop())
}

/// Kernel-side send to a process's user ring.
pub fn ipc_send(pid: u64, msg: Msg) -> bool {
    let procs = PROCS.lock();
    match procs.get(&pid) {
        Some(p) => p.ipc_to_user.push(msg),
        None => false,
    }
}

/// Kernel-side receive from a process's kernel ring.
pub fn ipc_recv(pid: u64) -> Option<Msg> {
    let procs = PROCS.lock();
    match procs.get(&pid) {
        Some(p) => p.ipc_to_kernel.pop(),
        None => None,
    }
}
