# Scoped security audit — CLI batch + by-ref spawn handles + tls port (2026-12-06)

**Profile:** standard (spawn/IPC trust boundary touched). **Scope:**
`rt/src/{process,sys,handle,net,lib}.rs` diffs, `rt/src/tls.rs` (new),
`user/tshtest` (new), the 27 CLI/text/archive/network tools (near-verbatim
upstream copies), xtask bins list + `--test-init` mode. Out of scope: kernel
(linux-rust), `vibeOS/libs/*` upstream, previously committed modules.

## Hunter pass findings

1. **`Command::handle_ref` raw-handle lifetime** (rt/src/process.rs) — the
   raw value is copied at `handle_ref` time; if the caller dropped the
   Handle and a new fd reopened at the same number before `spawn`, the
   child's staged duplicate would bind the wrong object. **Assessed:** the
   API contract (documented on the method) requires the handle to stay
   valid across the spawn; the shell's call sites hold their streams in
   `Launch<'a>` references that outlive it. A violation fails at
   `F_DUPFD` (EBADF) in the common case. **Recorded as a documented
   contract, not a fix** — the by-value `handle()` remains the safe
   default for temporaries.
2. **`spawn()` owned-vs-ref merge order** — refs first, then owned, then
   stderr; the stderr index declaration matches the final order in both
   branches. Verified against `env::declare`'s consumer (`take_stderr`).
   **No finding.**
3. **`sys::fd_obj_type`** — reads `st_mode` at offset 24 of a 144-byte
   stat buffer (x86_64 `struct stat` layout), maps to vibe object types.
   Bounded read of a kernel-written struct. **No finding.**
4. **`register_fd_public`** — registers an existing fd as a handle; no
   ownership transfer (the fd stays with the caller). Used only by the
   test init for its kernel-seeded std streams. **No finding.**
5. **`tls.rs`** — verbatim upstream module; the only port delta is
   `sys::socket_send` (a thin sendto wrapper; the deadline parameter is
   unused by the caller, nonblocking semantics preserved). TLS record
   parsing/verification is upstream-tested code. **No finding.**
6. **`net.rs` fixes since the last audit** — the netlink bind address now
   builds `AF_NETLINK as u16` (the earlier `u64.to_le_bytes()` slice
   mismatch was a panic, fixed); `fsid` halves cast through `u32`
   (sign-extension fixed pre-commit in the previous audit). **No new
   finding.**
7. **CLI tools** — near-verbatim upstream copies over the audited rt
   surface; no new syscall patterns beyond `fs`, `io`, `net` (read-only
   usage), `env`. **No finding.**
8. **xtask `--test-init`** — host-side image packing only; the test init
   reduces the packed set (no security surface). **No finding.**

## cve-now check

Classes searched: netlink parser OOB (prior run), TLS 1.3 client record
handling, spawn/fd-table misuse. The TLS stack is the upstream
pure-Rust `vibe-tls` (RFC 8446 state machine, constant-time crypto) — no
published CVEs against it; the port adds no parsing of its own. Zero
third-party dependencies — no package CVE surface.

**Verdict:** no confirmed findings outstanding; one documented API
contract (handle_ref lifetime).
