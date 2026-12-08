# Rustux kernel issues — userspace port evidence (recreated 2026-12-08)

(The original lived in /tmp and was lost to VM host migrations; this is the
canonical copy now. Userspace side: /home/zorin/RustuxOS.)

## 1. SMOKING GUN: fd teardown runs on LIVE processes (fdi=255 panic family)

Boot evidence, kernel run-558b (c02971a), GUI boot 2026-12-08 ~18:05:

```
[20.500] rustux: relfds pid=1 tgid=1 state=Blocked fdi=0 caller=6523:14
[20.500] rustux: fdt-FDI_NONE pid=1 tgid=1 ppid=0 state=Blocked wait=Poll rax=0x10f rip=0x5555000115fa caller=41652:20
rustux: PANIC: panicked at kernel/src/user.rs:41652:20:
index out of bounds: the len is 224 but the index is 255
```

Same-millisecond sequence: `relfds` runs against **pid 1 while it is merely
Blocked** (not Exited!), and the process's in-flight ppoll (rax=0x10f) then
hits FDI_NONE evaluating its fd table. `poll_revents` guards correctly
(out-of-range and None both return POLLNVAL), so index 255 must enter
`ofd_revents` either through the epoll-style direct scan or through a
`Some(255)` garbage entry — both consistent with the table being released
underneath the live poller.

Mechanism hypothesis for the kernel team: fd tables are shared/copied at
fork/clone; when any sibling in the sharing group exits, the release path
strips the shared table rather than just dropping a reference. run-558b made
fork construction table-resident — the refcounting/ownership of the shared
table is the prime suspect. The trigger frequency scales with fd churn
(spawn-heavy workloads: compositor session startup at ~20s, pipeline-heavy
shell load), which matches every observation userspace-side.

Additional data point: `relfds ... state=Exited fdi=255 caller=6523:14` lines
accompany **every** process teardown (even clean exits of pid 2-7, 46, 48) —
the release path itself walks into the sentinel even in the normal case.
This may be benign logging, but it means the sentinel is reachable in
non-panic paths too.

## 2. Impact on userspace (why this is our top blocker)

- GUI boots: panic fires deterministically at ~18-22s, right after the shell
  banner, before the compositor finishes session startup. Desktop has not
  rendered since run-557.
- Pipe-scale workloads: `cat file40k | wc -c` deadlocks invisibly (no
  processes exit, CPU spins) — consistent with pipe endpoints losing fds
  mid-stream. 8/32 KiB pipes complete byte-exact; 40 KiB never does.
  In-process channel traffic (same wire, no extra processes) passes 48 KiB+,
  so exposure scales with process/fd churn, not byte count.

## 3. Earlier items still open (from the original report)

- **sendmsg unix staging cap**: kernel sendmsg stages payloads in a 1024-byte
  stack buffer — any sendmsg > 1024 bytes gets EMSGSIZE regardless of ring
  space. Linux has no such cap. Userspace works around it (byte-only records
  go through sendto), but the divergence will bite any Linux binary
  recompiled as-is.
- **ppoll waiters never re-evaluated for unix sockets**: wake_pollers is not
  wired into the unix send/drain paths; only native WaitOn::UnixSend/UnixRecv
  blocking wakes correctly. Userspace works around with timeout-driven
  retries, but any poll(2)-based Linux program will deadlock.
- **UnixSend native blocking livelocks** (observed before the workaround).
- **Thread-group teardown race**: leader blocked in a futex wait when a
  sibling thread exits → whole process group torn down racily (pid 1
  exit(0) in sched tests) — probably the same root cause as item 1.
- **-smp >1 AP user-task dispatch wedges userspace** (run-557): boots must
  use -smp 1. run-558 affinity work may have changed this — untested.
- **Performance note**: the 4096-byte seqpacket ring plus atomic
  whole-record writes means one 2050-byte frame in flight at a time —
  strict ping-pong. Linux pipes achieve ~10-100x this throughput. Consider
  a bigger ring (Linux uses 64 KiB pipe buffers by default).

## 4. Fixed/verified working kernel-side (regression guards)

- exec loader, eventfd, cleartid, futex, nanosleep, getrandom — all correct.
- tmpfs mounts, /dev/fb0, evdev keyboard — working.
- seqpacket record semantics themselves (atomicity, one-record-per-recv)
  are correct — userspace fragmentation relies on them.
