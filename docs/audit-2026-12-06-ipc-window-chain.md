# Scoped security audit — 2026-12-06 (IPC + first window batch)

Scope: `rt/src/service.rs` (accept4 flags + nonblocking fcntl), `rt/src/handle.rs`
(PRESENT_DONE level semantics in wait_many, VMO duplicate), `rt/src/display.rs`
(interim full-repaint), `rt/src/fs.rs` (DirEntry mtime), `rt/src/sys.rs` (openat/fstat),
`app/` port (vibe-app copy + connect diagnostics), `user/about/`, `user/compositor/src/main.rs`
(device fallback, accept diagnostics), `xtask` image contents. Profile: quick. Hunter: self.

## Findings

1. VERIFIED: `accept4` drops SOCK_NONBLOCK because the kernel EINVALs it — nonblocking is
   applied with fcntl after, same result. The accept loop can't block the desktop now.
2. VERIFIED: `Handle::duplicate` for a local VMO mints a non-owning VmoRemote descriptor
   naming the same memory (pid = self). No double-unmap (only the original VmoLocal owns
   the mapping); the descriptor only authorizes process_vm_readv, which the kernel gates
   on ptrace-like permission. Lifetime caveat (original unmaps first -> reads fail, never
   memory-unsafe) documented in vmo.rs — matches the vibe-wm release protocol.
3. VERIFIED: wait_many PRESENT_DONE synthesis only ever ADDS the observed bit for display
   handles that asked for it; cannot spuriously satisfy other waiters.
4. VERIFIED: interim full-repaint copies the probed screen size with the same clipping —
   larger copy, same bounds. Marked INTERIM with the kernel gap (no KDSETMODE/fbcon
   suspend) it works around; remove when the kernel grows the control.
5. NOTED (kernel gap, out of scope for this repo): fbcon writes/scrolls the framebuffer
   concurrently with any compositor. Until the kernel gains a graphics-mode control,
   full-repaint masks the tearing at memcpy cost. Recorded in AGENTS.md.
6. NOTED: debug printlns in app/compositor go to serial only — no sensitive content
   (paths, pids, error kinds).

## cve-now check

Zero third-party dependencies — no dependency CVE surface. Syscall classes touched in
this batch: unix domain sockets + SCM_RIGHTS (kernel side already implements the
CVE-2024-53142-class input validation on cpio; unix socket parsing validates sockaddr
lengths per linux-rust user.rs). No action.

## Out of scope

Everything else in the repo.
