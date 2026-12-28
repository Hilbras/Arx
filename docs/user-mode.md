# Syscalls & User Mode

## Entry mechanism (`src/syscall.rs`)

MSR setup in `syscall::init()`:

| MSR | Value | Meaning |
|---|---|---|
| `STAR` (`0xC0000081`) | `(0x1B << 48) \| (0x08 << 32)` | syscall CS=0x08/SS=0x10; sysret CS=0x28|3 / SS=0x20|3 |
| `LSTAR` (`0xC0000082`) | address of `syscall_entry` | syscall entry point |
| `SFMASK` (`0xC0000084`) | `(1<<9)\|(1<<8)\|(1<<10)` | clear IF, TF, DF on entry |
| `EFER` (`0xC0000080`) | LSB (SCE) set | enable `syscall`/`sysret` |

GDT user descriptors (`src/gdt.rs`): `0x20` = user data (DPL=3), `0x28` =
user code (DPL=3, L=1). With `STAR[63:48] = 0x1B`, `sysretq` loads CS = 0x2B
(index 0x28, user code) and SS = 0x23 (index 0x20, user data) at CPL=3.

## `syscall_entry` (naked)

1. Saves user `RSP`, `RIP` (`RCX`), `RFLAGS` (`R11`), and `R8`, `R9`, `R10`
   into the GS-based `PerCpu` slots:
   `user_rsp`, `user_rip`, `user_rflags`, `user_r8`, `user_r9`, `user_r10`.
2. Shuffles the SysV-style arguments:
   `num=RAX`, `arg1=RDI`, `arg2=RSI`, `arg3=RDX`, `arg4=R10` →
   `RDI=num, RSI=arg1, RDX=arg2, RCX=arg3, R8=arg4`.
3. Switches to the kernel stack: `RSP = gs:[kernel_rsp]`, aligns to 16,
   reserves 32 bytes, spills `num,arg1,arg2,arg3`, calls `dispatch`.
4. Restores user registers (`R8..R10`), reloads `arg1..arg3` from the stack,
   restores `RSP`, `RCX=user_rip`, `R11=user_rflags`, and executes `sysretq`.

`jump_to_user(rip, rsp, rflags)` enters CPL=3 the same way (`sysretq`).

## Syscall numbers

| Number | Name | Arguments | Behaviour |
|---:|---|---|---|
| 1 | `SYS_WRITE` | `a1=ptr, a2=len` | validates read range, rejects control chars except `\n`/`\r`/`\t`, prints UTF-8, returns `len` |
| 2 | `SYS_IPC_SEND` | `a1=seq, a2=payload` | pushes a `Msg` onto the kernel ring |
| 3 | `SYS_IPC_RECV` | `a3=out_ptr` | pops a `Msg` and writes it to the validated writable user pointer |
| 4 | `SYS_EXIT` | `a1=exit_code` | marks the calling process exited with `a1` and kills its task |
| 5 | `SYS_BENCH` | — | no-op (defined under `feature = "bench"`) |
| 6 | `SYS_TEST_EXIT` | — | test-only: armed for T11 only; benchmark report if enabled; prints `T11 ... PASS`; `test::ok()` |

Errors return `u64::MAX` (`SYSCALL_ERR`). Unknown numbers also return
`SYSCALL_ERR`.

User-pointer validation accepts only ranges fully inside one mapped CPL=3
page, at most one page long: `is_valid_user_read_range` allows code/stack/msg
(`SYS_WRITE`), and `is_valid_user_write_range` allows stack/msg only
(`SYS_IPC_RECV`) — the code page is read-only.

## Kernel entries from CPL=3

`src/gdt.rs` installs a 64-bit TSS at selector `0x30`; `user_test::run()` sets
`TSS.RSP0` to the current kernel stack top before `jump_to_user`. A CPL=3
fault therefore switches to the kernel stack and `exc_dispatch` detects
`frame.cs & 3 == 3`, prints a `USER EXCEPTION` line, and calls
`sched::kill_current_task()` — the kernel keeps running instead of triple
faulting.

## User test task (T11)

`src/user_test.rs`:

- Cloned user PML4 (`clone_pml4_for_user`), kernel mappings shared
  supervisor-only; CR3 switches to it before `jump_to_user`. Maps:
  - `USER_CODE = 0x400000` — `PRESENT | USER` (RX only; blob copied to the
    frame through the identity map before mapping)
  - `USER_STACK = 0x401000` — `PRESENT | USER | WRITABLE | NO_EXEC`,
    `USER_STACK_TOP = 0x402000`
  - `USER_MSG = 0x403000` — RW, NX ("hello")
- Code is a hand-assembled byte blob:
  - normal mode: `mov eax,1; mov edi,0x403000; mov esi,5; syscall`, then
    compares `edi/esI` to verify user registers survived the syscall stub,
    then `SYS_TEST_EXIT`;
  - bench mode: 2000× `SYS_BENCH` loop then `SYS_TEST_EXIT`.
- Process manager: `src/process.rs` (`create`/`start`/`exit_current`/`wait`/
  `reap`) gives each process its own cloned PML4, state and exit code; T15
  (`process_test.rs`) runs a CPL=3 blob that calls `SYS_EXIT(42)`.
- `run()` masks the LAPIC timer and disables interrupts before page-table
  work, maps the pages into the cloned user PML4, sets `kernel_rsp` and
  `TSS.RSP0` from `sched::current_stack_top()`, arms `TEST_EXIT_ARMED`,
  switches CR3 to the user PML4, and calls
  `jump_to_user(USER_CODE, USER_STACK_TOP, 0x202)`. With SMAP enabled,
  syscalls bracket user-page accesses with `stac`/`clac` (`src/cpu.rs`).

Because T11 exits QEMU (`test::ok()`), it is the final step of a normal boot.
