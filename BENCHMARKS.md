# M7 benchmark comparison

Measured 2026-11-16 on QEMU 10.2.1 TCG, host Linux 7.0.0-43-generic x86_64,
4 logical CPUs. Both guests: 512 MiB RAM, 2 vCPUs, legacy virtio-blk
(`disable-modern=on`, `queue-size=128`), no network, serial monitor.
Benchmark guests were pinned to host CPUs 2-3; no soak was running during the
final benchmark. Results are TCG numbers, not native hardware numbers.

## Results

Lower is better for latency; higher is better for throughput. Arx values
are medians of three final-source runs.

| Metric | Arx | Linux 7.0.0 | Workload |
|---|---:|---:|---|
| Syscall round-trip | 546 ns | 4,008 ns | 2,000 no-op syscalls (Arx) vs `getpid` (Linux) |
| IPC round-trip | 13,305 ns | 5,486,500 ns | Arx SPSC ring push/pop in one task; Linux `socketpair` ping-pong across two processes |
| Context switches/s | 7,296 | 643 | Arx two-task cooperative `sched_yield`; Linux two-process pipe ping-pong |
| Block write | 0.45 MiB/s | 0.27 MiB/s | 512 B x 1,024, same disk image; Linux `O_DIRECT` with fallback |
| Block read | 0.83 MiB/s | 0.49 MiB/s | 512 B x 1,024, same disk image; Linux `O_DIRECT` with fallback |
| Page-fault handling | 17,533 ns/fault | 141,293 ns/fault | 4,096 kernel demand faults (Arx) vs user anonymous minor faults (Linux) |
| Page faults/s | 57,035 | 7,078 | same 4,096-fault loops |

Arx source lines (three final-source runs):

```text
BENCH arx block_write_kib_s=460 block_read_kib_s=329 bytes=524288 write_ticks=2552518697 read_ticks=3563383361
BENCH arx ipc_ns=18988 iterations=20000
BENCH arx ctxsw_per_s=7296 switches=10000 ns=1370524451
BENCH arx pagefault_ns=20509 pagefaults_per_s=48759 faults=4096
BENCH arx syscall_ns=3308 iterations=2000 ticks=15181974
TEST RESULT: PASS

BENCH arx block_write_kib_s=370 block_read_kib_s=850 bytes=524288 write_ticks=3171194151 read_ticks=1380862860
BENCH arx ipc_ns=8761 iterations=20000
BENCH arx ctxsw_per_s=7069 switches=10000 ns=1414436350
BENCH arx pagefault_ns=17533 pagefaults_per_s=57035 faults=4096
BENCH arx syscall_ns=305 iterations=2000 ticks=1403813
TEST RESULT: PASS

BENCH arx block_write_kib_s=1000 block_read_kib_s=1219 bytes=524288 write_ticks=1174823564 read_ticks=963404671
BENCH arx ipc_ns=13305 iterations=20000
BENCH arx ctxsw_per_s=8285 switches=10000 ns=1206927695
BENCH arx pagefault_ns=11430 pagefaults_per_s=87489 faults=4096
BENCH arx syscall_ns=546 iterations=2000 ticks=2506451
TEST RESULT: PASS
```

Linux source lines:

```text
BENCH linux tsc_hz=2463365016
BENCH linux syscall_ns=4008.1 iterations=2000
BENCH linux ipc_ns=5486499.6 iterations=2000 child=0
BENCH linux ctxsw_per_s=643 iterations=2000 child=0
BENCH linux block_write_mib_s=0.27 block_read_mib_s=0.49 bytes=524288
BENCH linux pagefault_ns=141292.5 pagefaults_per_s=7078 faults=4096 pages=4096
BENCH linux done
```

## Method

Arx benchmark build:

```sh
CARGO_TARGET_DIR=/tmp/arx-timerfix-bench-target cargo build --features bench \
  --target x86_64-unknown-none
timeout 180 taskset -c 2-3 qemu-system-x86_64 \
  -kernel /tmp/arx-timerfix-bench-target/x86_64-unknown-none/debug/arx-kernel \
  -m 512M -smp 2 -display none -serial stdio -no-reboot -net none \
  -device isa-debug-exit,iobase=0xf4,iosize=0x02 \
  -drive file=/tmp/arx-bench.img,format=raw,id=hd0,if=none \
  -device virtio-blk-pci,disable-modern=on,queue-size=128,drive=hd0
```

Linux benchmark guest uses the Ubuntu kernel package extracted without root,
a BusyBox initramfs, and a static C benchmark. Same QEMU memory, vCPU count,
disk geometry, virtio-blk options, and host CPU affinity as Arx.

## Caveats

- TCG is slow and noisy. The three final-source Arx runs ranged: syscall
  305-3,308 ns, IPC 8.8-19.0 us, context switches 7,100-8,300/s, page faults
  11-21 us, block write 0.36-0.98 MiB/s, block read 0.32-1.19 MiB/s. Treat
  ratios as order-of-magnitude, not final hardware numbers.
- Syscalls are not identical: Arx uses a no-op syscall; Linux calls
  `getpid`.
- IPC is not identical: Arx measures a shared-memory ring in one task;
  Linux measures a `socketpair` round-trip between two processes, including
  two context switches.
- Context switches are not identical: Arx counts cooperative yields;
  Linux counts process pipe ping-pong enforced by the scheduler.
- Page faults are not identical: Arx maps fresh kernel frames on demand;
  Linux records user-space minor faults on anonymous pages.
- Arx is a debug build with self-tests enabled; Linux is an unmodified
  distribution kernel with a minimal userland.

Despite the caveats, the matched 512 B block test is directly comparable and
shows higher median Arx write and read throughput in this run. Arx
syscall and demand-fault paths are faster in raw latency under TCG; IPC and
context-switch rows show the cost of Linux process isolation rather than an
equivalent ring primitive comparison.
