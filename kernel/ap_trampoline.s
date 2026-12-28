/* AP trampoline — runs in 16-bit real mode at physical 0x8000 (SIPI vector 8).
 *
 * The linker script places .ap_trampoline AT 0x8000 as its own PT_LOAD, so
 * absolute references inside resolve to their true low-memory addresses — no
 * PIC tricks, no runtime copy. QEMU's ELF loader loads it; the BSP just sends
 * SIPI(8).
 *
 * Control block at physical 0x5000 (written by the BSP):
 *   +0x00 u64 magic  = 0x4F475041 ("APGO")
 *   +0x08 u64 stack_top (virtual)
 *   +0x10 u64 ap_main fn pointer (virtual)
 *   +0x18 u64 gs_base (per-CPU struct, virtual)
 *   +0x20 u32 pml4_paddr (physical; loaded into CR3)
 *   +0x28 u64 done flag (AP writes 1 once ap_main is entered)
 */

    .equ AP_MAGIC, 0x4F475041
    .equ AP_BLOCK, 0x5000
    .equ AP_STACK_OFF, 0x08
    .equ AP_ENTRY_OFF, 0x10
    .equ AP_GS_OFF, 0x18
    .equ AP_PML4_OFF, 0x20
    .equ AP_DONE_OFF, 0x28

    .macro serchar c
    mov $0x3fd, %dx
1:  in %dx, %al
    test $0x20, %al
    jz 1b
    mov $0x3f8, %dx
    mov $\c, %al
    out %al, %dx
    .endm

    .code16
    .section .ap_trampoline, "ax"
    .global ap_trampoline_start
    .global ap_trampoline_end

ap_trampoline_start:
    cli
    cld
    xorw %ax, %ax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    mov $0x6f00, %sp

    /* Fill the real-mode IVT: 256 entries, all -> handler at 0x00e0. */
    xorw %di, %di
    xorw %bx, %bx
    mov $0x00e0, %cx
ivt_fill:
    mov %cx, %ax
    stosw                          /* offset word (ES:DI, DI starts 0) */
    xorw %ax, %ax
    stosw                          /* segment word = 0 */
    add $4, %bx
    cmp $0x400, %bx
    jne ivt_fill
    /* hlt-handler at 0x00e0 (linear): write "hlt; jmp 0" there via ES. */
    mov $0x00e0, %di
    mov $0xf4, %ax                 /* hlt */
    stosb
    mov $0xeb, %ax                 /* jmp $-2 (self) */
    stosb
    mov $0x00, %ax
    stosb

    /* Sanity: require the magic or park (ES=0 window). */
    /* Diagnostic A: write a constant 0x5a — proves the OUT path. */
    mov $0x5a, %al
    out %al, %dx
    /* Diagnostic B: read our own code bytes at 0x8000 (DS:BX=0x8000). */
    mov $0x8000, %bx
    mov 0(%bx), %al
    out %al, %dx
    mov 1(%bx), %al
    out %al, %dx
    mov 2(%bx), %al
    out %al, %dx
    /* Diagnostic C: dump 8 bytes of the control block via BX. */
    mov $AP_BLOCK, %bx
    mov 0(%bx), %al
    out %al, %dx
    mov 1(%bx), %al
    out %al, %dx
    mov 2(%bx), %al
    out %al, %dx
    mov 3(%bx), %al
    out %al, %dx
    cmpl $AP_MAGIC, AP_BLOCK
    jne park

    /* Flat GDT (same as boot.s): code 0x08, data 0x10. */
    lgdt ptr_gdt_desc

    /* Enter protected mode: jump to the 32-bit (L=0) code segment. */
    mov %cr0, %eax
    or $1, %eax
    mov %eax, %cr0
    ljmp $0x08, $pm_entry

park:
    cli
    hlt
    jmp park

    .code32
pm_entry:
    mov $0x10, %ax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    mov %ax, %fs
    mov %ax, %gs

    /* Enable PAE. */
    mov %cr4, %eax
    or $(1 << 5), %eax
    mov %eax, %cr4

    /* Load PML4 from the control block. */
    mov AP_BLOCK + AP_PML4_OFF, %eax
    mov %eax, %cr3

    /* EFER.LME + NXE. */
    mov $0xC0000080, %ecx
    rdmsr
    or $((1 << 8) | (1 << 11)), %eax
    wrmsr

    /* Enable paging. */
    mov %cr0, %eax
    or $0x80010000, %eax          /* PG | WP */
    mov %eax, %cr0

    /* Long-mode jump: L=1 code segment (0x18). LMA activates once PG=1 with
     * EFER.LME set — the jump into the L=1 descriptor completes the switch. */
    ljmp $0x18, $lm_entry

    .code64
lm_entry:
    mov $0x10, %ax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %ss
    xorl %eax, %eax
    mov %ax, %fs
    mov %ax, %gs

    /* GS_BASE = per-CPU struct (virtual address). */
    mov AP_BLOCK + AP_GS_OFF, %rax
    mov %rax, %rdi                /* arg0 for ap_main: &PerCpu */
    mov $0xC0000101, %ecx         /* IA32_GS_BASE */
    mov %rax, %rdx
    shr $32, %rdx
    wrmsr

    /* Stack up and jump into Rust. */
    mov AP_BLOCK + AP_STACK_OFF, %rsp
    andq $-16, %rsp

    /* Mark "AP entered". ES overrides are ignored in 64-bit mode, so use
     * the absolute identity-mapped address 0x5000+0x28 read by smp.rs. */
    movq $1, AP_BLOCK + AP_DONE_OFF

    mov AP_BLOCK + AP_ENTRY_OFF, %rax
    call *%rax

1:  cli
    hlt
    jmp 1b

    .align 8
gdt_start:
    .quad 0
    .quad 0x00CF9A000000FFFF      /* 0x08: 32-bit PM code (D=1, L=0) - first jump */
    .quad 0x00CF92000000FFFF      /* 0x10: data */
    .quad 0x00AF9A000000FFFF      /* 0x18: 64-bit code (L=1) - after EFER.LME */
gdt_end:
ptr_gdt_desc:
    .short gdt_end - gdt_start - 1
    .long gdt_start
    .short 0                      /* 16-bit lgdt reads a 6-byte descriptor */

ap_trampoline_end:
