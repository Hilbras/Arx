# Boot

## Entry path

QEMU's `-kernel` loader reads the ELF produced by `build.rs` and enters
`_start` in 32-bit protected mode via the PVH note (`XEN_ELFNOTE_PHYS32_ENTRY`).
The Multiboot2 header in `main.rs` is kept for GRUB compatibility.

`kernel/boot.s`:

1. `cli`, zero `.bss` from `__bss_start` to `__bss_end` (LLVM/Rust statics
   assume zeroed `.bss`).
2. Save the boot-info pointer passed in `EBX`.
3. Build page tables in `.bss`:
   - `PML4[0] → PDPT[0] → PD[0..511]`
   - each PD entry is `0x83` (present, writable, 2 MiB PS) covering 0..1 GiB.
4. `lgdt gdt64_ptr` with flat 64-bit code/data descriptors.
5. Enable PAE (`CR4.PAE`), load `CR3 = pml4`.
6. Set `EFER.LME | EFER.NXE` (so NX PTEs are legal).
7. Enable paging + write-protect (`CR0.PG | CR0.WP`).
8. Far jump to `0x08:long_mode_entry` (64-bit code), load data segments.
9. Set `RSP = stack_top` (64 KiB boot stack in `.bss`).
10. Call `kernel_main(boot_info_paddr)` with the saved boot-info pointer.

The GDT (`boot.s`, rebuilt with a TSS by `src/gdt.rs`) defines:

| Selector | Use |
|---|---|
| `0x00` | null |
| `0x08` | 64-bit kernel code (L=1) |
| `0x10` | 64-bit kernel data |
| `0x18` | 64-bit code alias |
| `0x20` | user data (DPL=3) — `sysret` SS |
| `0x28` | user code (DPL=3, L=1) — `sysret` CS |
| `0x30` | 16-byte 64-bit TSS descriptor |

`gdt::init()` runs at the start of `kernel_main` (after serial init): it
installs the same selectors plus the TSS, sets `iomap_base = 104` (no I/O
bitmap, so CPL=3 `in`/`out` faults), and loads `TR` with `ltr 0x30`.

After `PM` receives its own PML4, `harden::lock_image()` splits the 2 MiB
boot identity entries covering the kernel and applies section permissions
(see [Memory](memory.md) and [Security](security.md)); linker symbols
`__text_start/__text_end`, `__rodata_start/__rodata_end`,
`__data_start/__data_end`, `__bss_start/__bss_end` bound the sections.

## PVH boot info (`src/boot.rs`)

The PVH ABI has no checksum; `boot::parse` validates magic, version ≤ 1,
identity-map bounds/alignment for the struct and memmap pointer, entry count
≤ 128, and overflow-free region ranges. It supplies:

- `memmap_paddr` / `memmap_entries` — e820-style memory map
- `cmdline_paddr`
- `rsdp_paddr` — ACPI RSDP, consumed for the MADT

`BootInfo` keeps up to `MAX_REGIONS = 128` regions and exposes
`usable_regions()` filtering type `1` (`MEMMAP_USABLE`).

## Linker layout (`kernel/linker.ld`)

- load address `1 MiB`
- `PT_NOTE` segment for `.note.Xen` (required by the PVH loader)
- `.text` (includes `.multiboot_header`, must be within first 32 KiB),
  `.rodata`, `.data`, `.got`, `.bss`
- `__bss_start` / `__bss_end` symbols mark the bss extent; `__bss_end` is
  used as `kernel_image_end()` so the frame allocator never hands out kernel
  memory.

## `build.rs`

Assembles and links the assembly pieces before Rust linking:

1. `ap_trampoline.s` → ELF32 object → linked with a generated linker script at
   `0x8000` → flat binary `ap_trampoline.bin`.
2. `ap_trampoline.bin` is embedded via generated `ap_blob.s` (`.incbin`), so
   the kernel can copy it to physical 0x8000 at runtime.
3. `boot.s` and `task_switch.s` are assembled as 64-bit objects and passed as
   `cargo:rustc-link-arg`.

Uses host `cc` and `ld`. `cargo:rerun-if-changed` is emitted for each source.

## Assembler notes

- `.cargo/config.toml` sets target `x86_64-unknown-none`, linker script
  argument, `-zmax-page-size=0x1000`, `relocation-model=static`,
  `code-model=kernel`.
- `kernel/boot.s` also carries the legacy 32-bit Multiboot2 entry expectations;
  QEMU selects PVH through the `.note.Xen` note.
