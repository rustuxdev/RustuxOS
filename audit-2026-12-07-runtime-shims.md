# Scoped security audit — runtime ABI shims (2026-12-07, second pass)

Scope: `rt/src/handle.rs` (rights metadata, koid, cancel machinery, generation seeding,
mincore-committed VmoInfo), `rt/src/sys.rs` (raw-syscall dispatcher, mem_valid,
futex/timer validation). Out of scope: tests, kernel, other rt modules.

## Hunter pass

1. **mem_valid (mincore probe)**: validates presence only, not permissions. A page mapped
   unreadable passes the probe and the shim then copies through the raw pointer — a
   userspace emulation limit, documented. It cannot crash: the pages are present, so the
   copy never faults; it can only read/write memory the process owns anyway. No
   cross-process impact. Worst case: PROT_NONE pages — a copy into them faults and kills
   the caller. That is the *correct* ABI behavior (the vibeOS kernel returns FAULT only
   for unmapped memory too — write-permission faults kill the vibeOS caller as well),
   so behavior matches within the documented model.

2. **Cancel eventfd**: one extra permanent fd per process (lazy). With kernel MAX_FDS=16
   the fd budget shrinks by one — a resource-usage regression risk noted for the
   compositor's per-client budgeting. The eventfd write is nonblocking; a full counter
   loses wakeups only when earlier wakeups are still pending, which is harmless (the
   wakeup already happened). No race: release() frees the slot before signaling, so a
   woken waiter never sees the handle as live.

3. **Rights metadata**: enforcement is userspace-only — documented port weakening, not a
   new hole: the metadata never *grants* anything Linux would not already allow. Gaining
   rights is refused (INVALID), duplication without DUPLICATE refused (ACCESS). Object-
   type-appropriate full rights (resource-only bits never land on ordinary objects).
   Generation seeding (start at 1) closes the small-integer aliasing hole found in
   review: raw handle value `1` no longer decodes to slot 0 — confirmed as a real bug
   fixed before it could close the wrong object.

4. **timer/futex validation**: alignment checked before use (misaligned futex words are
   INVALID), wild addresses probed. No time-of-check/time-of-use concern beyond the
   documented single-process emulation scope.

## cve-now

Zero third-party dependencies (unchanged). Classes: handle-table aliasing (CWE-704-type
confusion analog) — internal, no external CVE exposure.

## Verdict

One real bug found and fixed in-pass (generation-zero aliasing). No open findings.
