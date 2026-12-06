# Scoped security audit — net port + monitor/settings apps (2026-12-06)

**Profile:** standard (network/IPC trust boundary). **Scope:** `rt/src/net.rs`
(new, ~1500 lines), diffs in `rt/src/{fs,sysinfo,sys,handle,channel,lib}.rs`,
`user/monitor` + `user/settings` (near-verbatim upstream copies), xtask bins
list. Out of scope: kernel (linux-rust), `vibeOS/libs/*` upstream, previously
committed modules.

## Hunter pass findings

1. **`FsStats.fs_id` sign extension** (rt/src/fs.rs) — `st.fsid[i] as u64`
   sign-extends the i32 halves of Linux `f_fsid`; a negative half would
   produce a bogus id. **Fixed:** cast through `u32` first. Severity: low
   (settings uses it only to distinguish filesystems).
2. **netlink reply parsing** (rt/src/net.rs `nl_walk`, dump loop) — the
   classic netlink OOB class (cf. CVE-2011-1823's negative-index shape):
   every message length is checked (`len < 16 || off + len > buf.len()`)
   and every RTA (`rta_len < 4 || a + rta_len > body.len()`); no unchecked
   indexing anywhere. The reply source is the kernel (trusted), the dump
   loop is deadline-bounded (500 ms) and chunk-bounded (4 KiB reads).
   **No finding.**
3. **Socket deadline waits** (`wait_ready`) — a past deadline saturates to
   rel=0 → poll timeout 0 → immediate `TIMED_OUT`; `DEADLINE_INFINITE`
   maps to an infinite ppoll. No unbounded wait on a bounded call.
   **No finding.**
4. **`connect_deadline` failure path** — failed sockets drop their `Handle`
   (fd closed) before trying the next address; no fd accumulation.
   **No finding.**
5. **`resolv_conf_servers`** — bounded to `DNS_MAX` (3), deduplicated,
   parsed from a root-owned file. **No finding.**
6. **monitor/settings** — near-verbatim upstream copies; the only port
   deltas are `net::interface()` (read-only) and `fs_id` (read-only).
   `settings` network page's write path (`configure`) returns
   `UNSUPPORTED` by design. **No finding.**

## cve-now check

Classes searched: netlink/rtnetlink socket privilege, parser OOB.
Relevant records: CVE-2011-1823 (trusting netlink senders — structurally
absent: we only parse kernel replies with checked bounds), CVE-2023-3106 /
CVE-2026-139201 (kernel-side netlink bugs — out of scope, kernel repo).
Zero third-party dependencies — no package CVE surface.

**Verdict:** no confirmed findings outstanding.
