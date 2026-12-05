# Scoped security audit — 2026-12-05 (compositor port batch)

Scope (diff since last audit commit): `rt/src/display.rs`, `rt/src/input.rs`,
`rt/src/sysinfo.rs`, `rt/src/initctl.rs` (channel-write fix), `user/compositor/src/*`
(clients.rs VMO-read adaptation, main.rs present path). Profile: quick. Hunter: self.

## Findings

1. **FIXED — display.rs `present_canvas` trusted damage rects** (memory-safety soundness):
   rect geometry derives from client-controlled window layout; unclipped, the unsafe slice
   construction could read outside the canvas. Now every rect is clipped to the probed
   screen geometry before use, width in u32 without overflow (`u64` sum), and the pwrite
   loop handles partial writes. Residual trust in `pixels`/`stride` args is internal to
   the compositor process (same trust domain) — documented in the SAFETY comment.
2. input.rs evdev parsing — verified bounded (`got/24 <= min(n,64)`, fixed-size buffer,
   no panics on malformed data beyond fixed-slice try_into which cannot fail). Clean.
3. sysinfo.rs /proc parsing — all fallible parses use `unwrap_or`/Option, fixed buffers,
   numeric dir filtering. Clean. Informational only: /proc contents are kernel-generated.
4. initctl.rs — handle is moved into the channel message exactly once (`write_raw`
   consumes on success); no double-close. Clean.
5. compositor clients.rs `Memory::read` — offset/len checked in pixels before the byte
   cast; multiplication cannot overflow because the pixel bound is `<= VMO_MAX/4`.
   `process_vm_readv` reads remote memory into a valid local slice; partial reads fail
   the frame copy, never expose uninitialized memory as pixels (read_at errors propagate).

## cve-now check

Zero third-party crates in the workspace (standing rule) — no dependency CVE surface.
Searched `process_vm_readv linux kernel` for the syscall class this batch leans on:
CVE-2020-25221 (vsyscall refcount via process_vm_readv/ptrace) and CVE-2021-47531
(drm mmap flags) are both implementation bugs in the *Linux* mm; they are noted as
hardening references for the Rustux kernel's own process_vm_readv walk (kernel-side,
out of scope here) — no action in this userspace diff.

## Out of scope

Everything else in the repo (recorded per rule).
