# RustuxOS — agent working rules

Source of truth for this repo. Read this fresh at the start of each
session — do NOT rely on remembered versions.

RustuxOS is the vibeOS userland and desktop ported onto the Rustux
kernel (a drop-in Linux-kernel replacement for Debian, x86_64). The
result: a modern graphical desktop environment that is fully Debian
compatible, reusing as much of vibeOS as possible.

## Repos and layout

- THIS repo (`/home/zorin/RustuxOS`): the port. `rt/` (vibe-rt port),
  `user/` (vibeOS programs, copied and adapted), `xtask/` (host build
  tool), `vibeOS/` (the upstream vibeOS tree — the pure libraries in
  `vibeOS/libs/*` are path dependencies, reused UNCHANGED).
- `/home/zorin/linux-rust`: the Rustux kernel repo. We do NOT modify
  the kernel as part of this port (a parallel kernel effort handles
  kernel-side gaps like evdev pointer events). We DO read it
  constantly — it is the ground truth for the ABI we target.
- `/home/zorin/RustuxOS/vibeOS/CLAUDE.md`: the vibeOS contract. It
  describes the ORIGINAL aarch64 bare-metal project, so much is
  irrelevant here — but its hard rules below are adopted.

## Hard rules (adopted from vibeOS, adjusted)

1. **Zero third-party crates.** Everything depends only on `core`,
   `alloc` (and `std` for host-side tools/tests). No crates.io
   dependencies, no vendored code.
2. **Stable Rust only.** No nightly features, no `build-std`.
3. **Light and fast.** Simple data structures, few allocations. No
   busy-waiting, no polling loops for I/O: everything is event driven
   (ppoll/futex in the port).
4. **`unsafe` is confined and justified.** Every `unsafe` block has a
   `// SAFETY:` comment. Wrap raw syscalls/pointers behind small safe
   APIs.
5. **Pure vibeOS libraries stay pure.** `vibeOS/libs/*` never make
   syscalls; they are host-testable. Do not edit them inside this
   repo unless the brief says so — the port boundary is `rt/` plus
   per-program glue.
6. **Everything is verified in QEMU.** A change is not done until
   `cargo xtask test` passes.
7. **Match Linux semantics.** The Rustux kernel is Linux-ABI
   compatible; when in doubt check `linux-rust/kernel/src` for exact
   behavior, errno values and edge cases — never guess.

## Build, run, test

- `cargo xtask build` — build userspace for `x86_64-unknown-none`
  (static-PIE ET_DYN, no libc, no interpreter).
- `cargo xtask image` — pack the initrd (newc cpio) + ESP superfloppy
  FAT image at `target/image/esp.img`. The initrd MUST carry
  `nvidia/ga102/gsp-test.bin` + `gsp-big.bin` (copied from linux-rust)
  or the kernel panics in its nvdriver boot selftests.
- `cargo xtask run` — boot QEMU (q35, OVMF, the linux-rust Makefile's
  device set: nvme/e1000e/virtio-net/rng/keyboard/tablet — the
  kernel's boot selftests probe for real devices, dropping devices
  makes the kernel panic).
- `cargo xtask test` — boot and grep serial output for a marker.
- QEMU success for the kernel's own suite is exit 33
  (isa-debug-exit); our own markers go through `-serial stdio`.

## Port architecture (decided — don't redesign casually)

- Userspace binaries are static-PIE ET_DYN. The kernel maps them at
  `LOAD_BIAS` (0x555500000000) and jumps to the entry — there is no
  interpreter, so `rt/src/start.rs::relocate_self` applies the
  R_X86_64_RELATIVE relocations itself as the very first step
  (before any static with pointer content is touched). Never bypass
  this: `_start` -> relocate -> parse stack -> runtime init.
- The kernel's user VA window is 0x4000_0000_0000..0x8000_0000_0000 —
  entries outside it are refused at spawn. Static (non-PIE) linking
  is impossible: prebuilt core/alloc carry 32-bit relocations that
  can't reach the window and build-std is forbidden.
- Channels → AF_UNIX/SOCK_SEQPACKET + SCM_RIGHTS; window buffers →
  private anon mmap + process_vm_readv (compositor-side ClientMemory
  impl); display → /dev/fb0 pwrite damage rects; input → evdev;
  services → abstract unix sockets @rustuxos/<name>; spawn →
  fork/execve + startup record memfd preserving the vibeOS blob
  format (see rt/src/start.rs, rt/src/process.rs).

## Known frontier: VMO coherence redesign (next task)

t_mem::shared_mapping proves `Vmo::map` needs FULL coherence: two mappings
of one VMO must share storage (write through one, read through the other)
at disjoint kernel-picked addresses. The current port points local-VMO
mappings at the backing store (coherent but no placement) and copies for
remote VMOs (placement but no coherence) — neither is right.

UPDATE 2 (2026-12-07): sysv shm is UNREACHABLE from 64-bit tasks in the
current kernel — syscall 117 dispatches to sys_setresuid in the native
table (syscall.rs:1010); sys_ipc only exists in the i386 compat table
(syscall.rs:1294). Runtime-proven: "shmget" returns 0 garbage, attaches
report success but back nothing. The full migration exists on branch
`shm-redesign-wip` (compiles; resume there). What the kernel effort must
land for it: wire the DIRECT x86_64 numbers in the native table —
shmget=29, shmat=30, shmctl=31, shmdt=67 — to sys_shmget/sys_shmat/
sys_shmctl/sys_shmdt, with shmat returning the full u64 address (the ipc
multiplex's u32 writeback truncation does not apply to the direct path),
plus raise MAX_SHM_SEGS/MAX_SHM_VMAS/SHM_MAX_PAGES. Meanwhile
MAP_SHARED|MAP_ANON mmap is proven working (write/read coherent) but has
no attach primitive, so it cannot back cross-process VMOs alone.

Original investigation (still accurate about the mechanism, wrong about
reachability):



- memfd mmap is COPY-IN at mmap time (private snapshot) — NOT coherent.
  MAP_SHARED file mappings are ENODEV in sys_mmap. Dead end.
- Real shared memory = sysv shm, reached ONLY through the syscall-117
  sys_ipc multiplex (x86_64 direct shmget=29/shmat=30 are NOT wired):
  op 23 shmget(key,size,flags), op 21 shmat(id,addr,flags) — retval is
  written indirectly through `third` (see user.rs:14399, write_task_u32),
  op 22 shmdt(addr), op 24 shmctl(id,cmd,buf).
- shmget(key=0 IPC_PRIVATE) always mints; ids are GLOBAL (generation in
  high bits) — passable to children in the startup record with ZERO fd
  cost (sidesteps MAX_FDS=16!). shmat aliases the same frames: coherent
  intra- AND cross-process, correct disjoint placement, kernel picks
  addresses.
- HARD KERNEL LIMITS (user.rs:165-167): MAX_SHM_SEGS=16 global,
  MAX_SHM_VMAS=8 per task, SHM_MAX_PAGES=512 (2 MiB max segment — one
  1280x800x4 window buffer is ~4 MB, too big!). The port should use shm
  for VMO backing AND the kernel effort should raise these limits
  (segments at least 64-256, pages at least 4096/seg for 16 MiB).

REDESIGN PLAN: Backing::VmoLocal { ptr, len } becomes { shmid, len };
Vmo::create = shmget+shmat (keep ONE attachment in the creator for
read_at); map/map_fixed = shmat (kernel picks addr / MAP_FIXED-style
fixed attach — shmat takes an address); remote VMOs carry the same
shmid, no pid+process_vm_readv needed; drop = shmdt + shmctl IPC_RMID
when refcount zero. read_at/write_at for remote = shmat+read+shmdt
(coherent!). The compositor can then mmap client window buffers directly
instead of process_vm_readv copying. unmap_partial becomes real munmap/
shmdt. Ungate: shared_mapping, user_memory_until_exhaustion.

Testsuite status at this point: basic::* pass through object_info;
mem:: passes lazy_commit + exhaustion(gated); frontier = shared_mapping.
tshtest runs mem::-only as a kernel-panic workaround (revert after the
kernel fd-table fix — see /tmp/rustux-panic-report.md).
The full kernel panic story and live repro are in that report.

## Kernel facts that shape the port (verify before relying — kernel evolves)

- Kernel `MAX_FDS` is **16** per process (user.rs) — every fd is precious.
- Kernel `MAX_UNIX` is **128** unix sockets+conns globally (raised from 16 in
  linux-rust 9572861 — a GUI session legitimately needs ~7: the initctl pair,
  a listener, and ~3 channel pairs per app; 16 was exhausted before the first
  app finished connecting, failing accept4 with ENFILE while the listener
  stayed READABLE — a userspace hot-spin).
  Spawn stages pass-downs with F_DUPFD above the stdio range, handles per
  spawn are capped at 12, and anything holding per-client fds
  (compositor!) must budget them. This limit is expected to rise with
  the parallel kernel work.
- User VA window 0x4000_0000_0000..0x8000_0000_0000; ET_DYN loaded at
  LOAD_BIAS 0x5555_0000_0000.

## Kernel seqpacket caps that shape the channel wire (verified by probe 2026-12-07)

- `write(2)`/`sendto(2)` on a seqpacket unix socket frame one record per
  call, cap UNIX_BUF-2 = 4094 payload bytes, direct from user memory.
- `sendmsg(2)` on unix sockets stages the payload in a **1024-byte stack
  buffer** kernel-side — EMSGSIZE past 1024 regardless of ring space.
  Linux has no such cap; documented in the kernel report. Therefore:
  fd-carrying records (SCM_RIGHTS, sendmsg-only) cap at 1024, byte-only
  records go through sendto at RECORD_CAP 2048 (pipelining in the 4096
  ring — a record above half the ring serialises writer/reader).
- rt/src/channel.rs fragments wire messages at those caps and reassembles
  on read; mid-message SHOULD_WAIT waits internally (never surfaces,
  would corrupt the stream).

## Working rules (adopted from linux-rust AGENTS.md)

- Unless otherwise specified, all code is Rust.
- After finishing a task, continue with the next one unless the user
  needs to answer questions or says stop.
- Scoped security audit per ~/.devin/rules/security-audit.md after
  code changes: the diff only, cve.now MCP check for the change's
  CVE classes, fix or record needs_validation.
- Mixed line endings exist in linux-rust kernel src (some files CRLF)
  — careful with full-file rewrites there.
- Batch-command cwd bug: `cd X && longjob &` parses the whole chain as
  backgrounded — use absolute paths for every file write in batch
  commands.
- The initrd/ESP are build artifacts: never hand-patch them; fix the
  xtask code that builds them.
- Commit working states as you go; do not push unless asked.

## Harness traps (learned the hard way, dec 7)

- `cargo xtask build` must list EVERY userland package. `init` was missing
  for weeks: every GUI boot silently ran a stale /init binary, and real
  fixes looked broken (the tmpfs /tmp "failure" was a pre-mkdir binary).
  When a boot behaves like old code, check the binary mtimes in
  target/x86_64-unknown-none/release/ before anything else.
- `pgrep -f`/`pkill -f` with a pattern that appears in YOUR OWN command
  line kills your own shell (hit 3x). Kill qemu by exact pid, or use a
  pattern not present in the kill command itself.
- Kernel seqpacket record cap is UNIX_BUF-2 = 4094 bytes — writes above
  EMSGSIZE. rt fd_write chunks at 4094 for everything (harmless for
  files, required for the channel/pipe sockets).
- Testsuite sweep: one module per VM boot (cross-module state stalls
  after mem::'s memory-exhaustion test — uninvestigated). Harness:
  RUSTUXOS_UTEST_MODULE=name:: cargo xtask run-tests, driven by
  /tmp/sweep.sh; per-module logs at /tmp/sweep-<mod>.log.
- crypto is CPU-heavy under TCG: a module boot needs ~4-7 min budget,
  not 2.

## Phase 6 state (tmpfs /tmp)

- init (and tshtest) mkdir a kernel vdir `/tmp` and mount a tmpfs over it
  at boot — writable scratch works, verified by the tshtest pipeline
  (`echo ttmpf > /tmp/tshx && cat /tmp/tshx | tr a-z A-Z` passes,
  fails=0 across all 7 cases).
- The kernel's tmpfs mount is uid-0-only, tmpfs-only fstype, target must
  be an existing vdir — the initrd is read-only and the cpio dir-entry
  trick does NOT work (a cpio entry named `tmp` counts as a FILE for the
  mount target check -> ENOTDIR; do not re-add it).
- /tmp lands mode 0755 root-only (mkdir_p hardcodes 0o755) — fine while
  everything runs as uid 0; must become 1777 if multiuser arrives.
- Harness lesson: `cargo xtask run-tests` dies loudly on build failure,
  so a stale /tmp/qemu-tests.log means the run never happened — always
  `rm` the log first and never swallow stderr with >/dev/null.

## Current limitations (by design, do not "fix" accidentally)

- Pointer input works: the kernel exposes the virtio-tablet as
  /dev/input/event1 (pixel-scaled EV_ABS + BTN_*, SYN_REPORT frames);
  the compositor polls it as a second InputQueue and draws a software
  cursor (Display::info reports FLAG_NO_HW_CURSOR — move_cursor /
  track_cursor are no-op stubs, do not rely on them). Verified
  2026-12-10: QMP abs moves track pixel-exact, BTN_LEFT opens the
  launcher and launches apps. Known separate issue: Terminal's
  channel UnixSend to the compositor stalls on launch (seqpacket
  ring serialization, pre-existing).
- Framebuffer is a fixed-resolution CPU canvas: no mmap, no
  modesetting — display writes go through lseek+write of damage rows
  (fbdev positional write; pwrite is block-device-only in the kernel).
- fbcon fights the compositor: kernel log output renders/scrolls in
  the same framebuffer and there is no KDSETMODE/graphics-mode control
  yet (parallel kernel work). Presents now honor damage rects; the
  compositor pushes a full-screen rect every 64th presented frame to
  repair fbcon scribbles (repainting 4 MiB per frame made the pointer
  unusably sluggish — reverted to damage-only + periodic repair).
- Kernel accept4 EINVALs SOCK_NONBLOCK ("no nonblocking sockets") —
  use fcntl O_NONBLOCK on listener/accepted sockets instead.
- newfstatat(AT_EMPTY_PATH) needs a valid pointer to an empty string,
  not NULL, and every path syscall wants a NUL-terminated string.

## Kernel status 2026-12-07 13:45 — ALL BOOTS BLOCKED on run-557

The kernel team landed run-557 (SMP AP user-task dispatch) at 12:36. Since
then EVERY boot fails pre-userspace: init executes ~20 KB of text then dies
with `#PF err=0x14` (instruction-fetch not-present) on first entry into one
deterministic text page (LOAD_BIAS+0x7000). The exec loader provably maps
every page — full analysis in /tmp/rustux-panic-report.md updates 2+3. The
kernel team is active and has the report. Do not burn time boot-testing
until their tree settles — a watcher (/tmp/kernelwatch.sh) retries
periodically. Everything userspace-side is committed and ready to verify:
channel fragmentation (54957c4), fd_write 2048 chunking, thread join fix,
/bin/init packing. First boots after the kernel heals: compare
`cat /bin/init | wc -c` vs `wc -c /bin/init` in the tshtest output (pipe
integrity), then run the full sweep, then archive::/text::/fs:: verdicts.

## Testsuite sweep state (2026-12-07 evening)

Per-module harness: `RUSTUXOS_UTEST_MODULE=<mod> RUSTUXOS_SERIAL=file:/tmp/log cargo xtask run-tests`.
Never run parallel boots (shared log corrupts). Sweep runner: /tmp/sweep2.sh pattern.

**FIXED — the big one**: `rt/thread.rs` trampoline closed the completion eventfd, but
CLONE_FILES shares the fd table — the close destroyed the eventfd under the joiner,
so EVERY thread join hung forever. Was the root cause of all sweep NO-RESULTs
(crypto::, sched::, term::, basic::). Fix: never close efd in the shim; JoinHandle owns it.
After the fix: mem:: 10/10, crypto:: 15/15 both pass with verdicts.

**Open test failures (real, non-hang):**
- text:: t_text.rs:87 — `sed -E 's/(a*)*b/x/g' a | wc -c` on a 100001-byte single-line
  file: got 1 byte, want 100001. grep on the same file passes. Investigation notes:
  input file is fine (grep reads it); sed is in a pipe. Kernel seqpacket semantics
  verified correct (one record per read, surplus discarded — Linux-accurate).
  Suspects: sed output write path or seqpacket large-stream behavior. Probe plan
  (add to tshtest cases): `cat /bin/init | wc -c` vs `wc -c /bin/init` (pipe
  streaming integrity with a big file), small-input sed sanity case.
- archive:: t_archive.rs:84 — `gzip -1 < a.txt | zcat > b.txt`: "gzip: stdin: TOO_BIG".
  fd_write chunks at 4094 (kernel record cap: UNIX_BUF-2, EMSGSIZE above) yet TOO_BIG
  persists. Note the error LABEL is the input name — gzip reports write-side errors
  under stdin's label, so this is likely still the stdout pipe write. Verify whether
  gzip's Dst::Out write path actually routes through fd_write (chunked) — check
  user/gzip/src tool.rs write path and rt/src/io.rs Stream::write.
- fs:: t_fs.rs:60 — `fs::stat("//bin///init")` failed because test images lacked
  /bin/init entirely. FIXED in xtask (a5591aa) — verify in next sweep.

**Kernel facts confirmed this session:**
- seqpacket rings: UNIX_BUF=4096 total bytes per direction; records are
  2-byte-le-len + payload; write pushes only when the WHOLE framed record fits free
  space; a 4094-byte record needs the ring completely empty. Correct but tiny —
  streaming works only because reader/writer run concurrently.
- read()/recvmsg on seqpacket: exactly one record per call, surplus past the buffer
  DISCARDED silently (Linux MSG_TRUNC semantics). Readers must use buffers >= 4094.
- eventfd: read/write/poll all implemented correctly in kernel.
- clear_child_tid IS implemented at thread exit (zero + futex_wake) — join machinery OK.
- getrandom: pure ChaCha20, never blocks, capped 4096/call (rt now chunks).

**Threading works**: probe + crypto::random_threads pass. sched:: long-running under
TCG — verify it's slowness not a hang (3 tests, scheduler stress).

## Boot-harness resilience (learned 2026-12-08, VM migration day)

- The VM may reboot without warning (host migrations). NEVER keep
  launcher scripts or serial logs in /tmp — use
  `target/bootlogs/` inside the repo (launch-mm.sh, launch-gui.sh,
  mm-serial.log). Recreate from git history if lost.
- Launch pattern that survives shell teardown:
  `setsid nohup target/bootlogs/launch-mm.sh > target/bootlogs/mm-build.log 2>&1 < /dev/null & disown`
- Footgun upgrade: ANY kill command whose pattern text appears in the
  same shell command line self-matches and kills the shell (pkill -f,
  pgrep -f). Kill in a SEPARATE exec call from the launch, or use
  `ps -eo pid,comm | awk '$2 ~ /^qemu/'` (comm never matches shells).

## Pipe-scale hang investigation state (2026-12-08)

- fk8/fk32 (8/32 KiB through pipes) byte-exact; fk40+ deadlocks hard
  (deterministic, no exits, CPU spins, no kernel panic).
- In-process chanprobe reproduces it: scale24/32 pass byte-exact,
  scale40 hangs — so spawn/sh/pipes/fd-passing are INNOCENT; the bug
  is in rt channel wire or the kernel seqpacket ring at >16-17
  fragments. Threshold bisect (33/34/35/36/38) in tshtest chanprobe,
  thread-isolated so stuck probes leak instead of hanging the boot.
- Kernel ring facts (verified in user.rs ~52515-52900): seqpacket
  writes are atomic whole-records with a 2-byte length prefix in a
  4096-byte ring (mod-indexed, monotonic head/tail); a 2048-payload
  record = 2050 frame so only ONE fits at a time — strict ping-pong.
  Reads consume exactly one record per recv; blocking paths park in
  WaitOn::UnixSend/UnixRecv. No accounting leak found by inspection.
- Stuck markers exist in rt (WSTUCK/RSTUCK in channel.rs, SRSTUCK in
  io.rs) but fd-2 of spawned pipeline children is NOT wired in the
  tshtest harness — markers invisible cross-process. In-process
  println probing is the working instrumentation.
