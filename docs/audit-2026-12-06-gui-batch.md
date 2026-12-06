# Scoped security audit — 2026-12-06 (GUI app batch)

Scope: `rt/src/fs.rs` (DirEntry mtime stat, Metadata.fs_id), `user/{widgets,calc,files,editor}/`
(verbatim vibeOS copies), `xtask` (package list). Profile: quick. Hunter: self.

## Findings

1. VERIFIED: DirEntry mtime stat path composition — base+name joined into a bounded String,
   stat failure degrades to 0, no injection surface (names from the kernel's getdents).
2. VERIFIED: fs_id = st_dev passthrough, used only for cross-device compare in file ops.
3. VERIFIED: user/* apps are byte-identical copies of the upstream vibeOS sources (already
   no_std + zero-dep by the standing rule); the trust boundary is the rt layer, audited in
   the previous rounds.

## cve-now check

Zero third-party dependencies — nothing to check upstream. No new syscall classes in this
diff (stat paths only).

## Out of scope

Everything else in the repo.
