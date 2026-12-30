//! M6: legacy virtio-blk over PCI. Probe bus 0, set up one virtqueue, and
//! verify a sector write/read round-trip with a checksum.

use crate::frame::FrameAlloc;
use crate::ipc::{Msg, Ring};
use crate::serial::{inl, inw, outl, outw};
use crate::spin::Mutex;
use core::ptr;
use core::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};

const PCI_CONFIG_ADDR: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

const VENDOR_VIRTIO: u16 = 0x1AF4;
const DEVICE_BLK_LEGACY: u16 = 0x1001;

// Legacy virtio PCI BAR0 register offsets.
const VIRTIO_PCI_HOST_FEATURES: u16 = 0x00;
const VIRTIO_PCI_GUEST_FEATURES: u16 = 0x04;
const VIRTIO_PCI_QUEUE_PFN: u16 = 0x08;
const VIRTIO_PCI_QUEUE_NUM: u16 = 0x0C;
const VIRTIO_PCI_QUEUE_SEL: u16 = 0x0E;
const VIRTIO_PCI_QUEUE_NOTIFY: u16 = 0x10;
const VIRTIO_PCI_STATUS: u16 = 0x12;
const VIRTIO_PCI_ISR: u16 = 0x13;
const VIRTIO_PCI_CONFIG: u16 = 0x14;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;

const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;

const BLK_REQ_OUT: u32 = 1; // guest -> device (write)
const BLK_REQ_IN: u32 = 0;  // device -> guest (read)
const SECTOR_SIZE: usize = 512;

static mut FRAMES: *mut FrameAlloc = ptr::null_mut();

const BLOCK_SLOTS: usize = 8;
const SUBMIT_FAILED: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct BlockCmd {
    write: bool,
    sector: u64,
    data_frame: u64,
    generation: u64,
}

impl BlockCmd {
    const EMPTY: BlockCmd = BlockCmd { write: false, sector: 0, data_frame: 0, generation: 0 };
}

struct CompletionQueue {
    msgs: [Msg; 32],
    len: usize,
}

impl CompletionQueue {
    const fn new() -> Self {
        Self { msgs: [Msg { seq: 0, payload: 0 }; 32], len: 0 }
    }

    fn push(&mut self, msg: Msg) -> bool {
        if self.len == self.msgs.len() {
            return false;
        }
        self.msgs[self.len] = msg;
        self.len += 1;
        true
    }

    fn take(&mut self, seq: u64) -> Option<Msg> {
        for i in 0..self.len {
            if self.msgs[i].seq == seq {
                let msg = self.msgs[i];
                self.msgs[i] = self.msgs[self.len - 1];
                self.len -= 1;
                return Some(msg);
            }
        }
        None
    }
}

// Core submits into SUB; driver task returns status through CMP. Submission
// `payload` carries the command slot; completion `seq` identifies the request.
static BLOCK_SUB: Ring<32> = Ring::new();
static BLOCK_CMP: Ring<32> = Ring::new();
static mut BLOCK_CMDS: [BlockCmd; BLOCK_SLOTS] = [BlockCmd::EMPTY; BLOCK_SLOTS];
static BLOCK_BUSY: [AtomicBool; BLOCK_SLOTS] = [const { AtomicBool::new(false) }; BLOCK_SLOTS];
static BLOCK_GEN: [AtomicU64; BLOCK_SLOTS] = [const { AtomicU64::new(0) }; BLOCK_SLOTS];
static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
static PENDING_COMPLETIONS: Mutex<CompletionQueue> = Mutex::new(CompletionQueue::new());
static mut DEVICE: Option<Device> = None;
static DRIVER_READY: AtomicBool = AtomicBool::new(false);
static FAULT_REQUESTED: AtomicBool = AtomicBool::new(false);
pub static DRIVER_FAULT_PENDING: AtomicBool = AtomicBool::new(false);
pub static DRIVER_FAULT_TASK: AtomicU64 = AtomicU64::new(0);
pub static DRIVER_FAULTED: AtomicBool = AtomicBool::new(false);

/// Called once at boot while `fa` is still live (same lifetime as user_test's
/// saved allocator pointer: the boot stack is never reclaimed).
pub unsafe fn setup(fa: &mut FrameAlloc) {
    FRAMES = fa;
}

unsafe fn config_read(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    let addr = 0x8000_0000u32
        | ((bus as u32) << 16)
        | ((dev as u32) << 11)
        | ((func as u32) << 8)
        | ((offset & 0xFC) as u32);
    outl(PCI_CONFIG_ADDR, addr);
    inl(PCI_CONFIG_DATA)
}

unsafe fn config_write(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    let addr = 0x8000_0000u32
        | ((bus as u32) << 16)
        | ((dev as u32) << 11)
        | ((func as u32) << 8)
        | ((offset & 0xFC) as u32);
    outl(PCI_CONFIG_ADDR, addr);
    outl(PCI_CONFIG_DATA, value);
}

/// Find the legacy virtio-blk PCI device and return its I/O BAR0 base.
unsafe fn probe() -> Option<u16> {
    for dev in 0..32u8 {
        let id = config_read(0, dev, 0, 0x00);
        let vendor = (id & 0xFFFF) as u16;
        let device = (id >> 16) as u16;
        if vendor != VENDOR_VIRTIO || device != DEVICE_BLK_LEGACY {
            continue;
        }
        let cmd = config_read(0, dev, 0, 0x04);
        // Enable I/O space + bus master so BAR0 responds.
        config_write(0, dev, 0, 0x04, cmd | 0x1 | 0x4);
        let bar = config_read(0, dev, 0, 0x10);
        if bar & 1 == 0 {
            crate::test::fail("T12 virtio-blk BAR0 is not I/O space");
        }
        let base = (bar & 0xFFFF_FFFC) as u16;
        return Some(base);
    }
    None
}

#[repr(C)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct BlkReq {
    kind: u32,
    reserved: u32,
    sector: u64,
}

unsafe fn io_read8(io: u16, off: u16) -> u8 {
    crate::serial::inb(io + off)
}
unsafe fn io_write8(io: u16, off: u16, v: u8) {
    crate::serial::outb(io + off, v);
}
unsafe fn io_write16(io: u16, off: u16, v: u16) {
    outw(io + off, v);
}
unsafe fn io_write32(io: u16, off: u16, v: u32) {
    outl(io + off, v);
}

fn checksum(buf: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in buf {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

unsafe fn alloc_zeroed() -> u64 {
    let f = (*FRAMES).alloc_frame().unwrap_or_else(|| crate::test::fail("T12 OOM"));
    ptr::write_bytes(f as *mut u8, 0, 4096);
    f
}

/// Virtio legacy uses 4096-byte vring alignment: the used ring lands at
/// queue_frame + 4096, so the queue needs two physically consecutive frames.
unsafe fn alloc_queue() -> u64 {
    // First-fit reuse makes adjacent frames uncommon after boot, so grab a
    // block and keep the first consecutive pair, freeing everything else.
    let mut frames = [0u64; 64];
    let mut n = 0;
    while n < frames.len() {
        frames[n] = (*FRAMES).alloc_frame().unwrap_or_else(|| crate::test::fail("T12 OOM queue"));
        n += 1;
    }
    frames.sort_unstable();
    let mut chosen = 0;
    for i in 1..n {
        if frames[i] == frames[i - 1] + 4096 {
            chosen = frames[i - 1];
            break;
        }
    }
    if chosen == 0 {
        crate::test::fail("T12 cannot get contiguous queue frames");
    }
    for &f in frames.iter() {
        if f != chosen && f != chosen + 4096 {
            (*FRAMES).free_frame(f);
        }
    }
    ptr::write_bytes(chosen as *mut u8, 0, 8192);
    chosen
}

struct Device {
    io: u16,
    queue_frame: u64,
    qsize: usize,
    used_generation: u16,
}

impl Device {
    unsafe fn init(io: u16) -> Device {
        // Reset, then acknowledge + claim driver.
        io_write8(io, VIRTIO_PCI_STATUS, 0);
        fence(Ordering::SeqCst);
        io_write8(io, VIRTIO_PCI_STATUS, STATUS_ACKNOWLEDGE);
        io_write8(io, VIRTIO_PCI_STATUS, STATUS_DRIVER);

        let features = inl(io + VIRTIO_PCI_HOST_FEATURES);
        crate::kprintln!("T12 virtio-blk device features = {:#x}", features);
        // Negotiate no optional features: 512-byte sectors, split virtqueue.
        io_write32(io, VIRTIO_PCI_GUEST_FEATURES, 0);

        let capacity_lo = inl(io + VIRTIO_PCI_CONFIG) as u64;
        let capacity_hi = inl(io + VIRTIO_PCI_CONFIG + 4) as u64;
        let capacity = capacity_lo | (capacity_hi << 32);
        crate::kprintln!("T12 virtio-blk capacity = {} sectors", capacity);
        crate::test::check(capacity >= 4, "T12 virtio-blk capacity too small");

        io_write16(io, VIRTIO_PCI_QUEUE_SEL, 0);
        let qsize = inw(io + VIRTIO_PCI_QUEUE_NUM) as usize;
        crate::test::check(qsize >= 8 && qsize <= 256, "T12 bad virtqueue size");

        let queue_frame = alloc_queue();
        // QEMU's legacy vring uses 4096-byte alignment: desc at 0, avail at
        // desc + 16*num, used at the next 4 KiB boundary.
        let avail_off = qsize * core::mem::size_of::<Desc>();
        let used_off = (avail_off + 4 + 2 * qsize + 4095) & !4095;
        crate::test::check(used_off + 4 + 8 * qsize <= 8192, "T12 virtqueue too large for two frames");

        io_write32(io, VIRTIO_PCI_QUEUE_PFN, (queue_frame >> 12) as u32);
        io_write8(io, VIRTIO_PCI_STATUS, STATUS_DRIVER_OK);

        Device { io, queue_frame, qsize, used_generation: 0 }
    }

    unsafe fn avail_off(&self) -> usize {
        self.qsize * core::mem::size_of::<Desc>()
    }
    unsafe fn used_off(&self) -> usize {
        (self.avail_off() + 4 + 2 * self.qsize + 4095) & !4095
    }

    /// One in-flight request; waits for the device, returns the status byte.
    /// `data_frame` is a caller-owned 4 KiB physical frame: header at +0,
    /// payload at +16, status at +528. Both tasks map it through the identity map.
    unsafe fn request(&mut self, write: bool, sector: u64, data_frame: u64) -> u8 {
        let desc = self.queue_frame as *mut Desc;
        let req = data_frame as *mut BlkReq;
        let status_ptr = (data_frame + 16 + SECTOR_SIZE as u64) as *mut u8;

        ptr::write_volatile(req, BlkReq {
            kind: if write { BLK_REQ_OUT } else { BLK_REQ_IN },
            reserved: 0,
            sector,
        });
        ptr::write_volatile(status_ptr, 0xFF);

        let data_flags = DESC_NEXT | if write { 0 } else { DESC_WRITE };
        ptr::write_volatile(desc.add(0), Desc {
            addr: data_frame,
            len: core::mem::size_of::<BlkReq>() as u32,
            flags: DESC_NEXT,
            next: 1,
        });
        ptr::write_volatile(desc.add(1), Desc {
            addr: data_frame + 16,
            len: SECTOR_SIZE as u32,
            flags: data_flags,
            next: 2,
        });
        ptr::write_volatile(desc.add(2), Desc {
            addr: data_frame + 16 + SECTOR_SIZE as u64,
            len: 1,
            flags: DESC_WRITE,
            next: 0,
        });

        let avail = (self.queue_frame + self.avail_off() as u64) as *mut u16;
        ptr::write_volatile(avail.add(2 + (self.used_generation % self.qsize as u16) as usize), 0);
        fence(Ordering::SeqCst);
        ptr::write_volatile(avail.add(1), self.used_generation.wrapping_add(1));
        fence(Ordering::SeqCst);

        io_write16(self.io, VIRTIO_PCI_QUEUE_NOTIFY, 0);

        let used = (self.queue_frame + self.used_off() as u64) as *const u16;
        let target = self.used_generation.wrapping_add(1);
        for _ in 0..50_000_000u64 {
            if ptr::read_volatile(used.add(1)) == target {
                break;
            }
            core::hint::spin_loop();
        }
        crate::test::check(
            ptr::read_volatile(used.add(1)) == target,
            "T12 virtio-blk request timed out",
        );
        self.used_generation = target;
        let _ = io_read8(self.io, VIRTIO_PCI_ISR);
        fence(Ordering::SeqCst);
        ptr::read_volatile(status_ptr)
    }
}

fn claim_slot() -> Option<usize> {
    let start = NEXT_SLOT.fetch_add(1, Ordering::SeqCst) % BLOCK_SLOTS;
    for i in 0..BLOCK_SLOTS {
        let slot = (start + i) % BLOCK_SLOTS;
        if !BLOCK_BUSY[slot].load(Ordering::Acquire)
            && BLOCK_BUSY[slot]
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            return Some(slot);
        }
    }
    None
}

fn release_slot(id: u64) {
    let slot = (id % BLOCK_SLOTS as u64) as usize;
    if BLOCK_GEN[slot].load(Ordering::Acquire) == id / BLOCK_SLOTS as u64 {
        BLOCK_BUSY[slot].store(false, Ordering::Release);
    }
}

/// Submit a block request. Returns `SUBMIT_FAILED` if no slot is free or the
/// submission ring is full. `data_frame` stays owned by the caller until the
/// completion arrives; the payload lives at `data_frame + 16`.
pub fn submit(write: bool, sector: u64, data_frame: u64) -> u64 {
    let Some(slot) = claim_slot() else { return SUBMIT_FAILED };
    let gen = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    let id = gen * BLOCK_SLOTS as u64 + slot as u64;
    BLOCK_GEN[slot].store(gen, Ordering::SeqCst);
    unsafe { BLOCK_CMDS[slot] = BlockCmd { write, sector, data_frame, generation: gen } };
    if !BLOCK_SUB.push(Msg { seq: id, payload: slot as u64 }) {
        BLOCK_GEN[slot].store(0, Ordering::SeqCst);
        BLOCK_BUSY[slot].store(false, Ordering::Release);
        return SUBMIT_FAILED;
    }
    id
}

/// Spin on the completion ring, yielding so the driver task can run.
/// Completions for other requests are cached by seq instead of dropped.
pub fn wait(id: u64) -> u8 {
    for _ in 0..10_000u64 {
        {
            let mut pending = PENDING_COMPLETIONS.lock();
            if let Some(msg) = pending.take(id) {
                release_slot(msg.seq);
                return msg.payload as u8;
            }
        }
        while let Some(msg) = BLOCK_CMP.pop() {
            if msg.seq == id {
                release_slot(id);
                return msg.payload as u8;
            }
            let mut pending = PENDING_COMPLETIONS.lock();
            if !pending.push(msg) {
                crate::test::fail("T13 completion cache full");
            }
        }
        crate::sched::sched_yield();
    }
    crate::test::fail("T13 block request timed out")
}

extern "C" fn driver_main() {
    DRIVER_READY.store(true, Ordering::SeqCst);
    loop {
        if FAULT_REQUESTED.swap(false, Ordering::SeqCst) {
            // Deliberate #PF in the driver's private address space. The IDT
            // recognizes the armed flag and task, kills this task, and resumes
            // the core. Recording the task prevents a timer-preempted core
            // from consuming the flag with an unrelated fault.
            DRIVER_FAULT_TASK.store(crate::sched::current_task_id(), Ordering::SeqCst);
            DRIVER_FAULT_PENDING.store(true, Ordering::SeqCst);
            unsafe { core::ptr::write_volatile(0xDEAD_BEEFu64 as *mut u8, 0x5A) };
        }
        if let Some(msg) = BLOCK_SUB.pop() {
            let slot = msg.payload as usize;
            if slot >= BLOCK_SLOTS || !BLOCK_BUSY[slot].load(Ordering::Acquire) {
                crate::test::fail("T13 invalid block submission slot");
            }
            let cmd = unsafe { BLOCK_CMDS[slot] };
            if cmd.generation != BLOCK_GEN[slot].load(Ordering::Acquire) {
                crate::test::fail("T13 stale block submission generation");
            }
            let st = unsafe {
                #[allow(static_mut_refs)] // driver is the sole device owner
                DEVICE.as_mut()
                    .unwrap_or_else(|| crate::test::fail("T13 block device not initialized"))
                    .request(cmd.write, cmd.sector, cmd.data_frame)
            };
            crate::test::check(
                BLOCK_CMP.push(Msg { seq: msg.seq, payload: st as u64 }),
                "T13 block completion ring full",
            );
            continue;
        }
        crate::sched::sched_yield();
    }
}

pub fn run_test() {
    crate::kprintln!("T12 PCI scan for virtio-blk...");
    let io = unsafe { probe().unwrap_or_else(|| crate::test::fail("T12 virtio-blk not found")) };
    crate::kprintln!("T12 virtio-blk BAR0 I/O = {:#x}", io);
    let mut dev = unsafe { Device::init(io) };

    let data_frame = unsafe { alloc_zeroed() };
    let pattern = unsafe {
        core::slice::from_raw_parts_mut((data_frame + 16) as *mut u8, SECTOR_SIZE)
    };
    for (i, b) in pattern.iter_mut().enumerate() {
        *b = ((i as u8).wrapping_mul(31)).wrapping_add(0x5A);
    }
    let want = checksum(pattern);

    let st = unsafe { dev.request(true, 0, data_frame) };
    crate::test::check(st == 0, "T12 virtio-blk write failed");

    pattern.fill(0);
    let st = unsafe { dev.request(false, 0, data_frame) };
    crate::test::check(st == 0, "T12 virtio-blk read failed");
    let actual = checksum(pattern);
    crate::kprintln!(
        "T12 virtio-blk write/read: want={:#x} got={:#x}",
        want,
        actual
    );
    crate::test::check(actual == want, "T12 virtio-blk checksum mismatch");
    crate::kprintln!("T12 virtio-blk read/write checksum: PASS");

    // Hand the device to a task with its own top-level page table. The core
    // only touches the device through the submission/completion rings.
    unsafe { DEVICE = Some(dev) };
    let driver_pml4 = {
        crate::page_manager()
            .clone_current_pml4_deep()
            .unwrap_or_else(|| crate::test::fail("T13 cannot allocate driver PML4"))
    };
    crate::sched::spawn_with_pml4(driver_main, driver_pml4);
    for _ in 0..10_000 {
        if DRIVER_READY.load(Ordering::SeqCst) { break }
        crate::sched::sched_yield();
    }
    crate::test::check(DRIVER_READY.load(Ordering::SeqCst), "T13 block driver did not start");

    // Async API: write a fresh pattern, read it back, verify checksum.
    let async_frame = unsafe { alloc_zeroed() };
    let async_buf = unsafe {
        core::slice::from_raw_parts_mut((async_frame + 16) as *mut u8, SECTOR_SIZE)
    };
    for (i, b) in async_buf.iter_mut().enumerate() {
        *b = ((i as u8).wrapping_mul(7)).wrapping_add(0xA5);
    }
    let async_want = checksum(async_buf);
    let id = submit(true, 1, async_frame);
    crate::test::check(id != SUBMIT_FAILED, "T13 async write submission rejected");
    crate::test::check(wait(id) == 0, "T13 async write failed");
    async_buf.fill(0);
    let id = submit(false, 1, async_frame);
    crate::test::check(id != SUBMIT_FAILED, "T13 async read submission rejected");
    crate::test::check(wait(id) == 0, "T13 async read failed");
    let async_got = checksum(async_buf);
    crate::kprintln!(
        "T13 async block API: want={:#x} got={:#x}",
        async_want,
        async_got
    );
    crate::test::check(async_want == async_got, "T13 async block checksum mismatch");
    crate::kprintln!("T13 async block read/write with completion ring: PASS");

    #[cfg(feature = "bench")]
    {
        const BLOCK_ITERS: u64 = 1024;
        let bytes = BLOCK_ITERS * SECTOR_SIZE as u64;
        let start = crate::tsc::read();
        for i in 0..BLOCK_ITERS {
            let id = submit(true, 1 + i, async_frame);
            crate::test::check(id != SUBMIT_FAILED, "BENCH block write submission rejected");
            crate::test::check(wait(id) == 0, "BENCH block write failed");
        }
        let write_ticks = crate::tsc::read().wrapping_sub(start);
        let start = crate::tsc::read();
        for i in 0..BLOCK_ITERS {
            let id = submit(false, 1 + i, async_frame);
            crate::test::check(id != SUBMIT_FAILED, "BENCH block read submission rejected");
            crate::test::check(wait(id) == 0, "BENCH block read failed");
        }
        let read_ticks = crate::tsc::read().wrapping_sub(start);
        let hz = crate::tsc::hz() as u128;
        let write_kib_s = bytes as u128 * 1_000_000_000
            / (write_ticks as u128 * 1_000_000_000 / hz + 1)
            / 1024;
        let read_kib_s = bytes as u128 * 1_000_000_000
            / (read_ticks as u128 * 1_000_000_000 / hz + 1)
            / 1024;
        crate::kprintln!(
            "BENCH arx block_write_kib_s={} block_read_kib_s={} bytes={} write_ticks={} read_ticks={}",
            write_kib_s,
            read_kib_s,
            bytes,
            write_ticks,
            read_ticks
        );
    }

    // T14: trigger a fault in the isolated driver. Core must keep running.
    FAULT_REQUESTED.store(true, Ordering::SeqCst);
    for _ in 0..10_000 {
        if DRIVER_FAULTED.load(Ordering::SeqCst) { break }
        crate::sched::sched_yield();
    }
    crate::test::check(DRIVER_FAULTED.load(Ordering::SeqCst), "T14 driver fault was not contained");
    crate::kprintln!("T14 block driver fault isolation: PASS");
}
