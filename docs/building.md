# Building

## Requirements

- Rust toolchain with the bare-metal target:

  ```sh
  rustup target add x86_64-unknown-none
  ```

- A host C compiler (`cc`/`gcc`) and `ld`: `build.rs` assembles the `.s` files
  and links the AP trampoline with them.
- `qemu-system-x86_64` on `PATH` for the test and soak harnesses. This repo
  ships a vendored QEMU under `.tools/bin/` (ignored by git), so in a checkout
  with that directory present use:

  ```sh
  PATH="$PWD/.tools/bin:$PATH" ./run-tests.sh
  ```

## Cargo configuration

`.cargo/config.toml` fixes the target and link flags:

```toml
[build]
target = "x86_64-unknown-none"
rustflags = [
    "-C", "link-arg=-Tkernel/linker.ld",
    "-C", "link-arg=-zmax-page-size=0x1000",
    "-C", "relocation-model=static",
    "-C", "code-model=kernel",
]
```

`Cargo.toml` defines two optional features: `soak` and `bench`, both
`panic = "abort"` in dev and release profiles.

## Commands

### Build only

```sh
cargo build --target x86_64-unknown-none
# output: target/x86_64-unknown-none/debug/arx-kernel
```

### Run the boot test suite

```sh
PATH="$PWD/.tools/bin:$PATH" ./run-tests.sh
# BOOT-TEST: PASS (exit 67)   on success
```

The script creates `/tmp/arx-blk.img` (1 MiB), boots QEMU with 512 MiB RAM,
2 vCPUs, `isa-debug-exit`, and a legacy `virtio-blk-pci` device, and writes
the serial log to `.tmp/test-serial.log`.

### Run benchmarks

```sh
cargo build --features bench --target x86_64-unknown-none
timeout 180 qemu-system-x86_64 \
  -kernel target/x86_64-unknown-none/debug/arx-kernel \
  -m 512M -smp 2 -cpu qemu64,+smep,+smap -display none -serial stdio \
  -no-reboot -net none \
  -device isa-debug-exit,iobase=0xf4,iosize=0x02 \
  -drive file=/tmp/arx-bench.img,format=raw,id=hd0,if=none \
  -device virtio-blk-pci,disable-modern=on,queue-size=128,drive=hd0
```

`BENCH arx ...` lines are printed before the final `TEST RESULT: PASS`.
Recorded results and caveats live locally in `.tmp/BENCHMARKS.md` (git-ignored).

### Run the soak test

```sh
./run-soak.sh                        # full duration (86400 s)
SOAK_SECONDS=600 ./run-soak.sh       # shorter smoke soak
```

- `SOAK_SECONDS` — timeout duration (default 86400)
- `SOAK_MIN_HEARTBEATS` — minimum `SOAK epoch=` lines (default 10)
- `SOAK_LOG` — log path (default `.tmp/soak.log`)
- On success prints `SOAK PASS: <elapsed>s, <n> heartbeats, epochs a..b, zero panics`
  and exits 0.

The soak build is `target/x86_64-unknown-none/debug/arx-kernel` with
`--features soak`.

### Clean build artifacts / local-only files

The repository `.gitignore` excludes:

- `/target/`
- `/.tools/` (vendored QEMU)
- `/.omnicode/`
- `/.tmp/` (plans, benchmarks, timing logs, AI memory)
- `*.deb`
- `*.log`

## Troubleshooting

| Symptom | Cause / fix |
|---|---|
| `can't find crate for core` / target missing | `rustup target add x86_64-unknown-none` |
| `cc for ap_trampoline failed` | install a host C compiler (`gcc`) |
| `stdbuf: failed to execute process: No such file or directory` | `qemu-system-x86_64` not on `PATH`; prepend `.tools/bin` |
| Boot test exits non-67 | inspect `.tmp/test-serial.log`; `TEST RESULT: FAIL — <msg>` names the failing check |
| Soak script reports non-124 exit | QEMU died early or the kernel failed; inspect the soak log |
