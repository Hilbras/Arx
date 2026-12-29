//! T15: process lifecycle — create a user process, let it run at CPL=3 and
//! call SYS_EXIT(42), then wait for it and reap it.

use crate::kprintln;

// mov eax,4 (SYS_EXIT); mov edi,42; syscall; ud2
static BLOB: [u8; 14] = [
    0xb8, 0x04, 0x00, 0x00, 0x00,
    0xbf, 0x2a, 0x00, 0x00, 0x00,
    0x0f, 0x05,
    0x0f, 0x0b,
];

pub fn run() {
    kprintln!("T15 spawning user process...");
    let pid = crate::process::create(&BLOB)
        .unwrap_or_else(|| crate::test::fail("T15 process::create"));
    crate::test::check(crate::process::start(pid), "T15 process::start");
    let code = crate::process::wait(pid)
        .unwrap_or_else(|| crate::test::fail("T15 process wait failed"));
    kprintln!("T15 process pid={} exit_code={}", pid, code);
    crate::test::check(code == 42, "T15 wrong process exit code");
    crate::test::check(crate::process::reap(pid), "T15 process reap");
    kprintln!("T15 process lifecycle: PASS");
    run_spawn_wait();
}

// T16: parent blob (37 bytes) + child blob (14 bytes) appended at 0x400025.
// parent: mov eax,7(SYS_SPAWN); mov edi,0x400025; mov esi,14; syscall;
//         mov edi,eax; mov eax,8(SYS_WAIT); syscall; mov edi,eax;
//         mov eax,4(SYS_EXIT); syscall; ud2
// child:  mov eax,4(SYS_EXIT); mov edi,7; syscall; ud2
static SPAWN_IMAGE: [u8; 51] = [
    0xb8, 0x07, 0x00, 0x00, 0x00,
    0xbf, 0x25, 0x00, 0x40, 0x00,
    0xbe, 0x0e, 0x00, 0x00, 0x00,
    0x0f, 0x05,
    0x89, 0xc7,
    0xb8, 0x08, 0x00, 0x00, 0x00,
    0x0f, 0x05,
    0x89, 0xc7,
    0xb8, 0x04, 0x00, 0x00, 0x00,
    0x0f, 0x05,
    0x0f, 0x0b,
    0xb8, 0x04, 0x00, 0x00, 0x00,
    0xbf, 0x07, 0x00, 0x00, 0x00,
    0x0f, 0x05,
    0x0f, 0x0b,
];

pub fn run_spawn_wait() {
    kprintln!("T16 spawning child process from a user process...");
    let pid = crate::process::create(&SPAWN_IMAGE)
        .unwrap_or_else(|| crate::test::fail("T16 process::create"));
    crate::test::check(crate::process::start(pid), "T16 process::start");
    let code = crate::process::wait(pid)
        .unwrap_or_else(|| crate::test::fail("T16 process wait failed"));
    kprintln!("T16 parent pid={} exit_code={}", pid, code);
    crate::test::check(code == 7, "T16 wrong parent exit code");
    crate::test::check(crate::process::reap(pid), "T16 process reap");
    kprintln!("T16 process spawn/wait: PASS");
}
