# Drivers

The only driver is a legacy virtio-blk block device (`src/virtio_blk.rs`). It
is probed by the core, then handed to an isolated driver task that owns it and
serves requests from the core over SPSC rings.

## PCI probe

- Legacy PCI config mechanism: address port `0xCF8`, data port `0xCFC`.
- Scans bus 0, devices 0–31 for vendor `0x1AF4` and device `0x1001`
  (legacy virtio-blk).
- Enables I/O space and bus-master in the PCI command register, then reads
  BAR0. The BAR must be an I/O BAR (`bar & 1 != 0`); its base is used for all
  device registers.

## Device initialisation

1. Reset status, acknowledge, set driver.
2. Read host features, negotiate none (`guest_features = 0`) — split
   virtqueue, 512-byte sectors.
3. Read device capacity (64-bit sector count at config offset `0x14`), require
   ≥ 4 sectors.
4. Select queue 0, read `qsize` (must be 8..=256).
5. Allocate a queue area of two **physically contiguous** frames (legacy vring
   requires 4 KiB alignment; `alloc_queue()` allocates up to 64 frames, sorts,
   keeps the first adjacent pair and frees the rest).
6. Layout inside the queue frames: descriptor table at offset 0, available
   ring after it, used ring rounded up to the next 4 KiB boundary. Validated to
   fit in 8192 bytes.
7. Write queue PFN, set `DRIVER_OK`.

## Request layout

Each request uses a caller-owned 4 KiB data frame (`data_frame`):

- `+0`: `BlkReq { kind: u32, reserved: u32, sector: u64 }` (16 bytes)
- `+16`: 512-byte sector payload
- `+528`: 1-byte device status

Descriptors:

| # | Address | Length | Flags |
|---:|---|---:|---|
| 0 | `data_frame` | 16 | `NEXT` |
| 1 | `data_frame + 16` | 512 | `NEXT` + (`WRITE` for reads) |
| 2 | `data_frame + 528` | 1 | `WRITE` |

The request is published in the avail ring, `QUEUE_NOTIFY` is written, and the
driver busy-polls the used ring for the corresponding generation (up to
50,000,000 spins), reads the ISR register, and returns the status byte.

## Async block API

Exposed to the core:

```rust
pub fn submit(write: bool, sector: u64, data_frame: u64) -> u64; // returns request id or SUBMIT_FAILED
pub fn wait(id: u64) -> u8;                                     // returns status byte, yields while waiting
```

- `BLOCK_SLOTS = 8` request slots; `claim_slot()` uses an atomic bitmap search
  with compare-exchange.
- Request ids encode a generation and slot: `id = gen * BLOCK_SLOTS + slot`.
- `BLOCK_SUB` / `BLOCK_CMP` are `Ring<32>` SPSC rings.
- `PENDING_COMPLETIONS` caches completions whose id does not match the waiter.
- `wait()` yields to let the driver task run and fails on timeout.

## Isolated driver task

- After T12 (synchronous checksum round-trip in the core), the device is moved
  into a static `DEVICE` and the driver is spawned with
  `sched::spawn_with_pml4(driver_main, cloned_pml4)`.
- `clone_current_pml4_deep()` deep-clones the PML4 tree: every non-huge
  page-table level gets private frames, so driver page-table mutations cannot
  affect the core (data frames stay shared). The driver sees the same identity
  map, heap and MMIO.
- `driver_main()` sets `DRIVER_READY`, pops submissions, runs the device
  request, pushes the completion, and yields when idle.

## Fault containment (T14)

- The core sets `FAULT_REQUESTED`; `driver_main` arms
  `DRIVER_FAULT_TASK = current_task_id()` and `DRIVER_FAULT_PENDING`, then
  writes to `0xDEAD_BEEF` to trigger a page fault in the driver task.
- `exc_dispatch` recognises the vector-14 fault with the armed task id and
  current task matching, prints the containment PASS line, sets
  `DRIVER_FAULTED`, and calls `sched::kill_current_task()`.
- The core observes `DRIVER_FAULTED` and continues; subsequent T10/T11 still
  run and the boot exits PASS.

## Known limits

- Legacy PCI I/O ports only, one queue of size ≤ 256, sector size 512, no
  MSI-X / modern virtio.
- No interrupt-driven completion; the driver polls the used ring.
- Only one request is in flight at a time per `request()` call.
- No network driver.
