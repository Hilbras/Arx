# Memory

Three layers: physical frames (`frame.rs`), page tables (`paging.rs`), and the
kernel heap (`heap.rs`). `memops.rs` supplies freestanding `memset`/`memcpy`
rules required by LLVM codegen.

## Physical frame allocator (`src/frame.rs`)

- 4 KiB frames (`FRAME_SIZE = 4096`).
- A bitmap of `u64` words in `.bss` (`BITMAP`, 1024×64 words = 512 KiB,
  covering up to 2 GiB of frames).
- `choose_span(bi, kernel_end, bitmap_bytes)` picks the **largest usable
  region** from the PVH memory map, clips its start up to `kernel_end`
  (`__bss_end`), rounds to 4 KiB, reserves leading frames for the bitmap, and
  caps `nframes` at `bitmap_bytes * 8` (512 KiB bitmap → 16 GiB max) so large
  RAM cannot overflow the bitmap in `.bss`.
- `alloc_frame()`: first-fit from a `next_free` hint, wraps once to catch
  freed low frames; marks the bit and advances the hint.
- `free_frame(paddr)`: clears the bit, rejects out-of-range or misaligned or
  double-free, lowers the hint.
- Locking: internal `acquire`/`release` saves RFLAGS.IF, disables interrupts,
  spins on `lock: AtomicBool`, restoring IF on release. Safe against timer
  ISR allocation.
- `frames_used()` / `frames_total()` are exposed for soak leak checks.

The allocator is handed out as a `'static` pointer via `static_cell` in
`main.rs`; `frame_allocator()` returns it for tests and soak.

## Page tables (`src/paging.rs`)

`PageTable` is a `#[repr(C)]` 512-entry table (`ENTRIES_PER_TABLE = 512`);
`PFlags` holds x86_64 PTE bits:

| Flag | Bit |
|---|---|
| `PRESENT` | 0 |
| `WRITABLE` | 1 |
| `USER` | 2 |
| `NO_CACHE` | 4 |
| `ACCESSED` | 5 |
| `DIRTY` | 6 |
| `HUGE` | 7 (PS: 2 MiB at PD level) |
| `GLOBAL` | 8 |
| `NO_EXEC` | 63 |

### `PageManager`

- `new(frames)`: allocates a fresh PML4, copies entry 0 of the current PML4
  so the boot identity map (0..1 GiB) is inherited.
- `map_page(vaddr, paddr, flags)`:
  - walks levels 0..3, allocating zeroed intermediate tables as needed;
  - **huge-page split**: if a PD entry has `PS=1`, allocates a 4 KiB PT and
    mirrors the 2 MiB region as 4 KiB entries (kernel leaves get `NX`), then
    replaces the huge entry with a table pointer;
  - **user propagation**: if the leaf is `USER`, marks every ancestor `U/S`
    and clears `NX` on ancestors (NX on any level blocks user fetch);
  - writes the leaf entry and executes `invlpg`.
- `unmap_page(vaddr)`: clears the leaf entry (does not free intermediate
  tables or the frame), `invlpg`.
- `translate(vaddr)`: walks the tables, handles huge entries, returns the
  physical address including the 4 KiB offset.
- `switch_to()`: `mov cr3`.
- `clone_current_pml4()`: allocates a frame and copies all 512 entries from
  the active PML4; lower tables remain shared.
- `clone_current_pml4_deep()`: recursively clones every non-huge page-table
  level. Used by the block driver so its page tables are private.
- `clone_pml4_for_user()`: clones the PML4 plus the `PML4[0] → PDPT[0] → PD[0]`
  path; user mappings split only the cloned copies. `from_pml4()` wraps an
  existing PML4 so `map_page` can map into the user table.
  `free_user_pml4()` reclaims those private table frames on process reap.
- `harden::lock_image()`: splits kernel-covering 2 MiB huge pages and applies
  section permissions (text RX, rodata R+NX, data/bss RW+NX, low 1 MiB RW+NX).
  `harden::set_page_rx(0x8000)` switches the AP trampoline page to RX after
  the copy in `smp::bring_up`.

Tests cover map/unmap/translate at `0x8000_0000` (T2) and the `bench` feature
uses demand faults over `0x9000_0000` for 4096 pages.

## Kernel heap (`src/heap.rs`)

- `HEAP_SIZE = 16 MiB`, mapped at virtual `0x1_0000_0000` (4 GiB), backed by
  frames reserved and zeroed at boot.
- Free-list allocator with boundary tags:
  - header 16 B: `[size_with_flag][next_offset]`
  - footer 8 B: `[size_with_flag]`
  - `FREE_FLAG = 1` marks a free block in the low bit of size; `FREE_END`
    terminates the list.
  - `MIN_BLOCK = 32` B; all sizes multiples of 16.
- `alloc`: first-fit over a LIFO free list, alignment-aware; splits a tail
  block when large enough; stores a back-pointer at `payload - 8` so `dealloc`
  can locate the block.
- `dealloc`: validates and merges with free neighbours in O(1) via header and
  footer flags; absorbed blocks are unlinked.
- Lock: `acquire` saves IF, `cli`, swaps an `AtomicUsize` lock; `release`
  restores IF.
- `stats()` returns `(used, allocs, frees)`.

## Memory-backed structures reserved at boot

- `HEAP_FRAMES` array in `.bss` records each heap frame's physical address.
- Frame allocation order at boot: heap frames are allocated and zeroed
  **before** page-table allocations, so zeroing cannot wipe a page table.

## Relevant constants

| Symbol | Value |
|---|---|
| `FRAME_SIZE` | 4096 |
| `HEAP_SIZE` | 16 MiB |
| `HEAP_VADDR` | `0x1_0000_0000` |
| `LAPIC_VADDR` | `0x1_0100_0000` |
| `PF_BASE` (bench) | `0x0000_9000_0000` |
| `SOAK_VADDR` | `0x0000_8000_0000` |
