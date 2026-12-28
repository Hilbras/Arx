/* Hilbras Arx kernel linker script — Multiboot2 (ELF) layout, 64-bit long mode.
 * Places the multiboot2 header first, then code/rodata/data/bss contiguously. */

ENTRY(_start)

PHDRS
{
    notes PT_NOTE FLAGS(4) ;        /* readable, for PVH loader */
    text  PT_LOAD FLAGS(5) ;        /* R+X */
    data  PT_LOAD FLAGS(6) ;        /* R+W */
}

SECTIONS
{
    . = 1M;                       /* Load at 1 MiB: conventional low-memory boundary. */

    /* The PVH note must sit in its own PT_NOTE segment for QEMU's -kernel loader. */
    .note.Xen ALIGN(4) : { KEEP(*(.note.Xen)) } :notes

    .text ALIGN(4K) : ALIGN(4K)
    {
        KEEP(*(.multiboot_header))/* MB2 magic must be within the first 32 KiB, 8-aligned. */
        *(.text)
        *(.text.*)
    } :text

    .rodata ALIGN(4K) : ALIGN(4K)
    {
        *(.rodata)
        *(.rodata.*)
    } :text

    .data ALIGN(4K) : ALIGN(4K)
    {
        *(.data)
        *(.data.*)
    } :data

    /* GOT: LLVM emits indirect-call dispatch slots here (memset/memcpy with
     * static relocation); they must live in the kernel image, not in frames
     * the allocator hands out. */
    .got ALIGN(8) :
    {
        *(.got)
    } :data

    .bss ALIGN(4K) : ALIGN(4K)
    {
        __bss_start = .;
        *(COMMON)
        *(.bss)
        *(.bss.*)
        . = ALIGN(4K);
        __bss_end = .;
    } :data

}
