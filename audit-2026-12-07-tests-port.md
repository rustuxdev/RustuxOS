# Scoped security audit — testsuite port + rt compat shims (2026-12-07)

Scope: `rt/src/{sys,fs,thread,display,handle}.rs` compat-shim/API additions and
`user/tests/**` (the 21k-line vibeOS suite, copied and arch-ported). Out of scope:
unchanged rt modules, vibeOS/libs (untouched), kernel.

## Hunter pass (manual, quick profile)

1. **`sys::object_wait_many` / `sys::object_info` are now safe fns taking raw pointers**
   — a Rust-soundness deviation: safe callers can pass invalid pointers and the shim
   slices them. Recorded as *accepted, documented*: the `sys` module is the raw-syscall
   compat layer whose entire contract is "the caller honors the vibeOS ABI", and its
   only consumers are the ported testsuite and programs written against that ABI. The
   alternative (unsafe fns) makes every testsuite call site a lie about what is unsafe.
   No escalation of real risk: the worst case is a wild read/write inside the process's
   own address space, identical to what the safe Rust tests could already do with the
   rest of the `sys` raw layer (e.g. `syscall()`).

2. **`thread::JoinHandle::info()`** reads the ctid cell volatily. Sound: `join()` consumes
   self and frees the cell only after the kernel zeroed it; while a `JoinHandle` is alive
   the cell is valid. No race: exit zeroes it via the kernel's clear-tid, which is exactly
   the state transition being observed.

3. **`fs::Lines` / `BufReader::lines`** — chunk copies are bounded by the buffer length;
   no unsafe at all.

4. **`Display::framebuffer_vmo`** returns a fresh anonymous VMO — no shared state, no
   rights confusion (documented: not live screen memory; rights non-reducible in port).

5. **x86 asm substitutions in test children** (`ud2`, `int3`, `rdmsr`, `movaps`):
   deliberate-fault probes that only ever run in disposable child processes; the crash is
   the test input. `rdmsr`/`wrmsr` in user mode cannot affect the kernel (#GP before any
   MSR access). No new attack surface in shipped code paths.

6. **Gated assertions (secrets rights, display rights, raw handle validation)** weaken
   *test coverage*, not runtime security posture — the port already documents that Linux
   has no capability-handle model. No production code was weakened to make tests pass.

## cve-now check

Zero third-party dependencies (unchanged). Query for the change's CVE classes
(rust asm userspace memory safety): no matches. The syscall-shim and fd-table classes
were covered in earlier audits; no new classes introduced.

## Verdict

No confirmed findings requiring fixes. One documented soundness deviation (item 1),
accepted as inherent to a raw-syscall compatibility layer.
