# Scoped security audit — 2026-12-06 (compositor boot fixes)

Scope: `rt/src/sys.rs` (openat NUL-termination, fstat empty-path pointer),
`rt/src/fs.rs` (map_static read-leak instead of file mmap), `rt/src/display.rs`
(lseek+write present path), `rt/src/input.rs` (path NUL), `user/compositor/src/main.rs`
(device-open fallback, font diagnostics). Profile: quick. Hunter: self.

## Findings

1. FIXED (boot bug, security-adjacent): `openat` callers passed non-NUL-terminated paths —
   the kernel reads a C string, so the byte slice overrun read adjacent rodata. Not a
   controlled-infoleak (kernel-side read into a copied buffer, bounds-clamped by the
   kernel's own validation) but undefined content in the path lookup. Fixed centrally:
   `sys::openat` copies unterminated paths into a bounded 4 KiB stack buffer, rejects
   longer. No truncation, no unterminated reads.
2. VERIFIED: `fstat` empty-path now passes a valid static NUL — matches Linux's
   AT_EMPTY_PATH contract exactly.
3. VERIFIED: `map_static` read loop is bounded by metadata size, no OOB; leak is
   deliberate and documented.
4. VERIFIED: present path lseek+write per damage row — fd is compositor-exclusive,
   single-threaded; the clipping added in the previous audit still gates all geometry.
   kernel-side fb_write_at clamps to the mapped framebuffer regardless.

## cve-now check

CVE classes in this diff: path parsing/NUL termination — no third-party deps (zero
crates, standing rule). The kernel-side cpio reader already implements the
CVE-2024-53142 name-termination guard (verified in linux-rust/kernel/src/cpio.rs).
Nothing further.

## Out of scope

Everything else in the repo.
