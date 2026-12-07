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

The likely correct redesign: VMO = memfd, map = mmap of the memfd fd
(MAP_SHARED) — real shared pages, correct placement, cross-process
coherence via fd passing. INVESTIGATE FIRST: does the kernel's mmap
support memfd-backed fds (user.rs sys_mmap: FdKind::Ram/File only? is a
memfd a File?), does shm_mmap (MAP_SHARED|MAP_ANON, SHMSEGS) attach by
key across exec? Choose whichever the kernel truly supports. This also
unblocks: shared_mapping, unmap_partial (munmap of a copy currently
unmaps nothing real), user_memory_until_exhaustion (currently gated),
the compositor's process_vm_readv pixel-copy overhead.

Testsuite status at this point: basic::* pass through object_info;
mem:: passes lazy_commit + exhaustion(gated); frontier = shared_mapping.
tshtest runs mem::-only as a kernel-panic workaround (revert after the
kernel fd-table fix — see /tmp/rustux-panic-report.md).
The full kernel panic story and live repro are in that report.

## Kernel facts that shape the port (verify before relying — kernel evolves)

- Kernel `MAX_FDS` is **16** per process (user.rs) — every fd is precious.
  Spawn stages pass-downs with F_DUPFD above the stdio range, handles per
  spawn are capped at 12, and anything holding per-client fds
  (compositor!) must budget them. This limit is expected to rise with
  the parallel kernel work.
- User VA window 0x4000_0000_0000..0x8000_0000_0000; ET_DYN loaded at
  LOAD_BIAS 0x5555_0000_0000.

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

## Current limitations (by design, do not "fix" accidentally)

- No pointer/mouse input reaches userspace yet: the kernel drops
  EV_REL/EV_ABS before evdev (parallel kernel work will fix). The
  desktop is keyboard-driven until then; input.rs already decodes
  all event types so pointer support activates with zero changes.
- Framebuffer is a fixed-resolution CPU canvas: no mmap, no
  modesetting — display writes go through lseek+write of damage rows
  (fbdev positional write; pwrite is block-device-only in the kernel).
- fbcon fights the compositor: kernel log output renders/scrolls in
  the same framebuffer and there is no KDSETMODE/graphics-mode control
  yet (parallel kernel work). Until then display.rs repaints the full
  screen each frame (INTERIM hack, marked in the code).
- Kernel accept4 EINVALs SOCK_NONBLOCK ("no nonblocking sockets") —
  use fcntl O_NONBLOCK on listener/accepted sockets instead.
- newfstatat(AT_EMPTY_PATH) needs a valid pointer to an empty string,
  not NULL, and every path syscall wants a NUL-terminated string.
