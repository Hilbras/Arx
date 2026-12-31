# IPC

`src/ipc.rs` implements shared-memory single-producer/single-consumer (SPSC)
rings, exposed to user mode through syscalls and used by the driver API.

## Message

```rust
pub struct Msg { pub seq: u64, pub payload: u64 }
```

## Ring

```rust
pub struct Ring<const N: usize> {
    head: PaddedHead,   // AtomicUsize, align(64)
    tail: PaddedTail,   // AtomicUsize, align(64)
    slots: UnsafeCell<[Msg; N]>,
    lock: Mutex<()>,
}
```

`PaddedHead`/`PaddedTail` are `#[repr(C, align(64))]` wrappers so the
producer index and consumer index never share a cache line (no false
sharing between the two sides of the ring).

- Generic over capacity `N`; the ring is full when
  `head.wrapping_sub(tail) >= N` and empty when `tail == head`.
- `push(msg)` / `pop()` use release/acquire on the indices so a written slot
  is visible before the publishing index.
- An IRQ-safe spinlock (`spin::Mutex<()>`) serialises each whole push/pop,
  because the rings are global and a timer preemption between load and store
  must not expose a half-updated ring.
- `reset()` zeroes both indices under the lock.
- `unsafe impl Sync for Ring<N>`: documented SPSC invariant — head and tail
  are written by different sides and slot access is gated by the indices and
  the lock.

## Per-process rings

Each `Process` owns its own `ipc_to_user: Ring<64>` and `ipc_to_kernel:
Ring<64>` pair. `SYS_IPC_SEND` pushes to the calling process's `ipc_to_kernel`;
`SYS_IPC_RECV` pops from its `ipc_to_user` and copies the `Msg` to a validated
user pointer. (The old global
`TO_USER`/`TO_KERNEL` rings remain in `src/ipc.rs` for the T10 benchmark.)

The block driver API uses its own rings (`BLOCK_SUB`, `BLOCK_CMP`, both
`Ring<32>`) in `src/virtio_blk.rs`.

## T10 IPC benchmark

`ipc::benchmark()`:

- 20,000 iterations of push/pop ping-pong across both rings, verifying
  `seq`/`payload` integrity on every round-trip.
- Measures TSC ticks via `tsc::read()`, converts to ns using TSC `hz()`.
- Asserts `ns_per < 100_000`, prints the timing line, and prints
  `T10 shared-memory ring IPC: PASS`.
- Under `feature = "bench"` also prints:
  `BENCH arx ipc_ns=... iterations=...`.

## Design notes and limits

- One trap per message is still the model; the documented goal is batching
  wakeups so one syscall covers a batch of messages (not yet implemented).
- The ring indices are cache-line padded (`PaddedHead`/`PaddedTail`,
  `align(64)`), so producer and consumer indices never false-share. The
  whole-operation spinlock remains until batched wakeups land (see
  [Roadmap](roadmap.md)).
- Ring capacity is fixed at 64 (kernel/user) and 32 (block API).
