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
}
