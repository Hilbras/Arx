/* Multiboot2 entry stub — 64-bit long mode bring-up.
 *
 * QEMU/GRUB enter here in 32-bit protected mode, paging OFF, EAX = magic
 * (0x36d76289), EBX = physical pointer to the Multiboot2 info structure.
 *
 * We identity-map the low 1 GiB with 2 MiB huge pages, enable PAE + long mode,
 * load a flat GDT, jump to 64-bit code, then call kernel_main. All of this lives
 * in one assembly file so we never mix 32-bit objects into a 64-bit link. */

    .equ STACK_SIZE, 65536

    /* PVH ELF note: QEMU's -kernel loader requires this to enter at _start in
     * 32-bit protected mode (the Multiboot-compatible entry point). */
    .section ".note.Xen", "a"
    .balign 4
    .long xenhv_end - xenhv_start           /* namesz */
    .long pvh_start_end - pvh_start         /* descsz */
    .long 18                              /* type = XEN_ELFNOTE_PHYS32_ENTRY */
xenhv_start:
    .asciz "Xen"
xenhv_end:
pvh_start:
    .long _start
pvh_start_end:

    .section .text
    .code32
    .global _start
    .extern kernel_main

_start:
    cli

    /* --- Zero .bss: neither the PVH loader nor SeaBIOS clears it for us, and
     * Rust statics (incl. memset indirect-call slots) assume zeroed .bss. --- */
    xorl %eax, %eax
    movl $__bss_start, %edi
    movl $__bss_end, %ecx
    subl %edi, %ecx
    shrl $2, %ecx                  /* .bss is 4K-aligned; clear by u32 words */
    cld
    rep stosl

    /* Save the multiboot2 info pointer before paging clobbers registers. */
    movl %ebx, boot_info_ptr

    /* --- Build page tables: identity map 0..1 GiB via 2 MiB huge pages. ---
     * PML4[0] -> PDPT[0] -> PD[0..511]; each PD entry maps a 2 MiB frame.
     * Tables live in .bss; the Multiboot loader zeroes .bss before jumping here. */
    movl $pml4, %edi
    movl $pdpt, %eax
    orl  $0x3, %eax                 /* present + writable */
    movl %eax, (%edi)

    movl $pd, %eax
    orl  $0x3, %eax
    movl %eax, 4096(%edi)           /* PDPT[0] -> PD */

    leal 8192(%edi), %edi           /* EDI -> PD base */
    movl $0x83, %eax                /* present + writable + PS (huge page) */
    movl $512, %ecx                 /* 512 x 2 MiB = 1 GiB */
1:  movl %eax, (%edi)
    addl $0x200000, %eax            /* next 2 MiB frame (low bits kept) */
    addl $8, %edi                   /* advance one 8-byte PD entry */
    decl %ecx
    jnz 1b

    /* --- Load GDTR (flat 64-bit model). --- */
    lgdt gdt64_ptr

    /* --- Enable PAE (CR4.PAE, bit 5). --- */
    movl %cr4, %eax
    orl  $(1 << 5), %eax
    movl %eax, %cr4

    /* --- Point CR3 at PML4. --- */
    movl $pml4, %eax
    movl %eax, %cr3

    /* --- Set LM (bit 8) + NXE (bit 11) in EFER MSR (0xC0000080). NXE makes
     * the no-execute bit (PTE bit 63) legal; without it, any NX PTE faults. --- */
    movl $0xC0000080, %ecx
    rdmsr
    orl  $(1 << 8 | 1 << 11), %eax
    wrmsr

    /* --- Enable paging (CR0.PG, bit 31) + write protect (bit 16). --- */
    movl %cr0, %eax
    orl  $(1 << 31 | 1 << 16), %eax
    movl %eax, %cr0

    /* --- Far jump to 64-bit code, loading CS from the new GDT. --- */
    ljmp $0x08, $long_mode_entry

    .code64
long_mode_entry:
    /* Reload data-segment registers to the flat model. */
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    xorl %eax, %eax
    movw %ax, %fs
    movw %ax, %gs

    /* Set up the stack (identity-mapped, within the 1 GiB window). */
    movabsq $stack_top, %rsp
    andq  $-16, %rsp

    /* First arg = Multiboot2 info pointer (saved physical addr). */
    movl boot_info_ptr(%rip), %edi
    call kernel_main

    /* kernel_main should not return; halt if it does. */
1:  cli
    hlt
    jmp 1b

    /* --- Data used by the stub. --- */
    .section .data
    .align 8
.global gdt64_start
gdt64_start:
    .quad 0                         /* null descriptor */
    .quad 0x00AF9A000000FFFF        /* code: base 0, limit 4G, access 0x9A, G=1 L=1 D=0 */
    .quad 0x00CF92000000FFFF        /* data: base 0, limit 4G, access 0x92, G=1 D=1 */
    .quad 0x00AF9A000000FFFF        /* 0x18: 64-bit code alias (IDT gates use this) */
    .quad 0x00CDF2000000FFFF        /* 0x20: user data (DPL=3), sysret SS */
    .quad 0x00AFFA000000FFFF        /* 0x28: user code (DPL=3, L=1), sysret CS */
gdt64_end:
.global gdt64_end

gdt64_ptr:
    .short gdt64_end - gdt64_start - 1
    .quad gdt64_start

    .align 4
boot_info_ptr:
    .long 0

    /* Page tables: PML4(1) + PDPT(1) + PD(1), each 4 KiB aligned. */
    .section .bss
    .align 4096
pml4:
    .skip 4096
pdpt:
    .skip 4096
pd:
    .skip 4096
stack_bottom:
    .skip 65536
    .global stack_top
stack_top:
