# RustuxOS userspace → kernel team report, 2026-12-16

Tested against kernel `b7d1427e` (run-658 era), userspace `9700baa`.
Context: full RustuxOS desktop (vibeOS-derived userland) booting on the
Rustux kernel, running real unmodified Debian binaries (bash, apt, dpkg).

## ACTIVE BUG — memory corruption under apt/dpkg load (the last chromium blocker)

### Evidence

GUI boot (`-smp 1` — single vCPU), kernel booted fine, desktop up, in a
terminal: `apt update` completes (fetched 8941 kB at 115 kB/s), then
`apt install chromium` — several dpkg runs complete successfully, then:

```
[173.510] rustux: user: pid 18 usr/bin/dpkg exit(0) ofds 37 tabs 8 slots 56 refs 56 tcps 0
[177.710] rustux: user: pid 19 usr/bin/dpkg exit(0) ofds 37 tabs 8 slots 56 refs 56 tcps 0
[178.610] rustux: user: pid 8  usr/bin/apt  exit(0) ofds 33 tabs 7 slots 50 refs 50 tcps 0
[265.060] rustux: user: pid 21 usr/bin/dpkg exit(0) ofds 38 tabs 8 slots 57 refs 57 tcps 0
[265.210] rustux: user: pid 22 usr/bin/dpkg exit(0) ofds 39 tabs 8 slots 58 refs 58 tcps 0
rustux: PANIC: panicked at kernel/src/smp.rs:597:21:
index out of bounds: the len is 32 but the index is 959791360
```

### Analysis

`smp.rs:597` is `batch[n] = (q[h].f, q[h].arg)` in `work_drain`, `q` the
per-cpu 32-slot work ring (WORK_CAP=32 = the len in the panic). `h` is
loaded once from `WORK_HEAD[c]` and advanced only as `(h+1) % WORK_CAP` —
so by the ring's own invariant `h < 32` always. Index 959791360 means
**the initial `WORK_HEAD[c]` load itself was garbage**: the static was
overwritten by a wild write from somewhere else in the kernel.

This boot is `-smp 1`: one vCPU, no cross-cpu pushers, no true parallelism
— so this is NOT an SMP memory-ordering race in the work queue itself.
It is memory corruption, and the workload that triggers it is heavy
fork/exec/mmap/fd-churn: dpkg unpacking a large package tree.

Prime suspects given the history (the fdi=255 fd-table corruption family
you fixed in run-558b/robust-list era): a stray write in the enlarged
fd/ofd table structures, or in whatever statics neighbour WORK_HEAD in
the kernel image. The pattern across months is consistent: corruption
surfaces in *statics* (fd tables, then poll internals, now work queues)
under sustained fork/exec/fd-churn load — if there is a common allocator
or table boundary bug, it is probably still at large.

### Repro

Boot the RustuxOS desktop image, open the terminal, run:

```
apt update && apt install chromium
```

The kernel dies within minutes, deep into dpkg's unpack phase. Everything
up to the panic works — apt update completes, multiple dpkg runs exit 0 —
so this repro is deterministic-enough and needs no synthetic harness.

## CONFIRMED FIXED — thanks, verified from userspace

These were in my earlier reports and are now confirmed working:

- **fd-table teardown on live processes (fdi=255 / user.rs:416xx)** — the
  near-deterministic GUI-boot panic is gone; compositor session starts
  clean every boot tested this week.
- **ppoll waiters never re-evaluated for unix sockets** — `wake_pollers`
  is now wired through the unix paths (user.rs ~50952/51077/52130).
  Userspace still carries timeout-retry workarounds; they're harmless,
  and I can retire them once confirmed in a stress test.
- **AP user-task dispatch (-smp wedge)** — booting with multiple vCPUs
  no longer wedges userspace (your own boots use -smp 4; the RustuxOS
  image still uses -smp 1 out of caution, will retest).
- **MAX_FDS** raised past 16 — apt/dpkg processes show ofds 37+.
- **Thread robust-list/futex work** — thread joins stable; userspace
  testsuite mem:: 10/10, crypto:: 15/15 back in December, and the
  thread-join eventfd path has not regressed.

## STILL OPEN / worth a look (lower priority, older reports)

- **sendmsg unix staging cap** — as of December the kernel's sendmsg
  path staged unix payloads in a 1024-byte stack buffer and returned
  EMSGSIZE for anything larger regardless of ring space (Linux carries
  no such cap; plain write/sendto bypass it). Unverified whether the
  current tree still has it — easy check: sendmsg of 2048 bytes on a
  seqpacket socket should succeed. Userspace works around it, but any
  stock glibc binary using sendmsg with large iov will hit it.
- **Unix seqpacket ring is 4096 bytes** — atomic whole-record writes mean
  one ~2 KiB frame in flight at a time (strict ping-pong). Correct but
  slow: pipes throughput-capped vs Linux's 64 KiB pipe buffers. Consider
  growing UNIX_BUF.
- **Performance under TCG**: fine for a demo, but if there's low-hanging
  fruit in fork/exec paths it would help — apt/dpkg fork constantly.

## What userspace verified working this week (for your regression suite)

- Real Debian binaries end-to-end: bash 5.2 interactive in the GUI
  terminal, apt update with real archive fetch over HTTP, dpkg unpacks.
- virtio-tablet pointer input through the compositor, software cursor.
- Pipe integrity byte-exact up to 48 KiB in-process, 32 KiB through
  spawned pipelines (the fragmentation layer userspace carries because
  of the 4096 ring).
- Networking: DNS resolution, sustained 115 kB/s HTTP fetches.

Contact: the RustuxOS repo (github.com/rustuxdev/RustuxOS) —
rustux-panic-report.md in-tree has the running history.
