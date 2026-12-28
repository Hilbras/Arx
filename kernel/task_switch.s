/* Context switch: save callee-saved registers + rsp of `prev`, restore those
 * of `next`. Stack images are laid out by Task::spawn / the switch itself.
 *
 * Saved-register image on a task's kernel stack (top = highest address):
 *   [rsp+56] rbx
 *   [rsp+48] rbp
 *   [rsp+40] r15
 *   [rsp+32] r14
 *   [rsp+24] r13
 *   [rsp+16] r12
 *   [rsp+8]  <- reserved (fn ptr slot for new tasks)
 *   [rsp+0]  <- return address (switch_to's ret / task_entry for new tasks)
 *
 * switch_to(prev, next): RDI=&prev Task, RSI=&next Task.
 */

    .section .text
    .global switch_to

switch_to:
    /* Save callee-saved registers onto the CURRENT kernel stack. */
    pushq %rbx
    pushq %rbp
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12

    /* Save stack pointer into prev->rsp (offset of `rsp` field in Task:
     * id(8) + rsp(8) -> rsp at offset 8). */
    movq %rsp, 8(%rdi)

    /* Load next's stack pointer, then its address space (Task.pml4 @ +16).
     * Loading CR3 flushes the TLB; kernel mappings are shared by all tasks. */
    movq 8(%rsi), %rsp
    movq 16(%rsi), %rax
    movq %rax, %cr3

    /* Restore next's registers. */
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    popq %rbp
    popq %rbx

    /* `ret` into next's saved return address (task_entry for new tasks). */
    ret
