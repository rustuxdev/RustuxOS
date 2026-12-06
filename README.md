# RustuxOS

A modern graphical desktop environment for the
[Rustux](https://github.com/rustuxdev/Rustux) kernel — the vibeOS userland and
desktop, ported from aarch64 bare-metal onto Rustux's Linux-ABI x86_64
userspace. The result is a from-scratch Rust desktop that is fully Debian
compatible underneath: it runs as ordinary Linux-ABI programs on a
drop-in Linux-kernel replacement.

The upstream desktop is [vibeOS](https://github.com/DimitriFourny/vibeOS) —
a tiny, clean-room OS for arm64 written in Rust. RustuxOS reuses everything
that made it good: the pure `no_std` libraries (2D graphics, widget toolkit,
wire protocol, compositor engine, terminal emulator, JSON/HTTP/text/crypto
stacks) are linked **unchanged** as path dependencies, and the port boundary
is exactly the runtime (`rt/`) plus per-program glue. Nothing in the upstream
libraries was modified.

## What runs today

Every claim below is verified in QEMU against the real Rustux kernel
(`cargo xtask test`), with screendumps as the acceptance evidence:

- **The desktop boots.** The compositor is pid 1 (`/init`), opens
  `/dev/fb0` and the evdev keyboard, loads the bundled TrueType fonts from
  the initrd, and renders the Lagoon desktop — wallpaper, bottom panel,
  clock, status icons — at 1280×800.
- **Windows work end to end.** Keyboard → launcher (Alt+F1) → app spawn
  (fork/execve) → unix-socket channel connect → shared window buffers
  (private anon mmap read live by the compositor through
  `process_vm_readv`) → composited, occlusion-correct overlapping windows
  with taskbar entries.
- **The GUI apps launch**: the widgets gallery, calculator, file manager
  and text editor all render and run.
- **The terminal works**: the terminal emulator spawns the shell through a
  channel-based session, and the interactive shell runs — prompt, line
  editing, command execution, builtins (`echo`, `mem`, `ps`, ...), exit
  statuses, all against the ported runtime.

## How the port works

Rustux is a Linux-ABI kernel, so the port maps vibeOS's object model onto
Linux mechanisms one layer down, keeping the public API of `vibe-rt`
identical so the applications compile nearly unchanged:

| vibeOS mechanism | RustuxOS port |
|---|---|
| Kernel channels (bytes + handles) | `AF_UNIX`/`SOCK_SEQPACKET` + `SCM_RIGHTS` fd passing |
| Shared VMOs (window surfaces) | private anon `mmap`, read cross-process via `process_vm_readv` |
| Display object + damage presents | `/dev/fb0` CPU canvas, `lseek`+`write` of damage rects |
| Input queues | evdev (`/dev/input/event*`), all event types decoded |
| Services (name → channel) | abstract-namespace unix sockets `@rustuxos/<name>` |
| `spawn` with startup handles | `fork`/`execve` + a startup record in an inherited memfd, preserving the vibeOS blob format (`args`/`env`/handles) |
| Kernel timers | `timerfd` (monotonic, `TFD_NONBLOCK`) |
| Sockets, DNS, interface state | Linux sockets, UDP DNS resolver + `/etc/hosts`, AF_NETLINK route dumps + `/etc/resolv.conf` |

Userspace binaries are static-PIE `ET_DYN` (no libc, no interpreter, zero
third-party crates — `core`/`alloc` only). The kernel maps them at
`LOAD_BIAS` and jumps to the entry; `rt/src/start.rs` applies the
`R_X86_64_RELATIVE` relocations itself as the very first step, then parses
the startup blob (native `argv`/`envp` are rebuilt into the same vibe
format, so `env`/args/startup-handle code is shared verbatim).

## Honest scope

- **No pointer/mouse input yet**: the kernel currently drops
  `EV_REL`/`EV_ABS` before evdev (a parallel kernel rung). The desktop is
  keyboard-driven until then; `rt/src/input.rs` already decodes every event
  type, so pointer support activates with zero changes here.
- **`MAX_FDS` is 16** per process in the kernel — the compositor budgets
  its per-client fds accordingly; expected to rise with kernel work.
- **No ICMP ping sockets** (`PingSocket` reports `UNSUPPORTED`), no network
  reconfiguration (netlink is GET-only in the kernel), no DHCP state — the
  interface state is read from netlink dumps and `/etc/resolv.conf`.
- The framebuffer is a fixed-resolution CPU canvas: no mmap, no
  modesetting; presents are damage-rect writes.

## Layout

- `rt/` — the ported runtime (`vibe-rt`): syscall layer, handle table,
  channels, fs, threads, display/input/sysinfo/initctl/session/net — the
  only place the vibeOS API meets Linux syscalls
- `app/` — the ported `vibe-app` glue (compositor connection, window
  buffers, event loop, dialogs)
- `user/` — the programs: `compositor` (also packed as `/init`),
  `terminal`, `sh`, `about`, `widgets`, `calc`, `files`, `editor`,
  `monitor`, plus `hello`/`hprobe` spikes
- `xtask/` — host build tool: builds the userland, packs the initrd
  (newc cpio) + ESP image, boots QEMU, runs the boot tests and the e2e
  screendump scripts
- `vibeOS/` — the upstream tree; `vibeOS/libs/*` are path dependencies,
  reused unchanged
- `AGENTS.md` — the working rules for this repo
- `audit-*.md` — the scoped security-audit records per landed batch

## Build & test (Ubuntu 24.04 / Zorin OS 18.1)

Verified with cargo 1.100 via rustup, QEMU 8.2.2 + OVMF, mtools:

```sh
rustup target add x86_64-unknown-none
sudo apt install qemu-system-x86 ovmf mtools

cargo xtask build   # builds the userland for x86_64-unknown-none (static-PIE)
cargo xtask image   # packs target/image/esp.img (initrd cpio + FAT ESP)
cargo xtask test    # boots QEMU and checks the boot-test marker on serial
cargo xtask run     # boots the desktop under QEMU (add a display to watch it)
```

The kernel comes from the sibling
[Rustux](https://github.com/rustuxdev/Rustux) checkout (`/home/zorin/linux-rust`
on the dev machine): the image carries its `nvidia/ga102` selftest blobs and
boots with the same QEMU device set its Makefile uses.

## Milestones

| Commit | Milestone |
|---|---|
| `7eb32fc` | **The boot spike.** Workspace skeleton; a static-PIE `hello` self-relocates, runs as pid 1 and prints on the Rustux kernel. |
| `3d89ff0` | **The runtime core.** `vibe-rt` ported: syscall layer, handle table, channels over `AF_UNIX`+`SCM_RIGHTS`, fs, threads, spawn machinery — plus the first scoped security audit. |
| `3a53dab` | **Display + input.** fbdev canvas with damage-rect presents; evdev keyboard decoding. |
| `f05fa09` | **The compositor port.** Live client-memory reads (`process_vm_readv`), sysinfo/initctl/input/display rt modules; the compositor builds. |
| `2d04b0e` | **The desktop boots.** Compositor as pid 1 renders the Lagoon shell on the Rustux kernel via fbdev. |
| `7a51710` | **First window.** `about` renders end to end: launcher → spawn → channel connect → VMO pixel sharing → composite. |
| `79b8e60` | **The GUI batch.** widgets/calc/files/editor ported and launching in overlapping windows. |
| `65aea7f` | **The terminal + shell.** `vibe_rt::session` ported; terminal + interactive `sh` work — prompt, line editing, builtins, exit statuses. Two real bugs fixed on the way: startup handles were dropped by RAII before `main` ran, and a blocking timerfd drain stalled app event loops after their first frame. |

## Relationship to the upstream projects

- **[vibeOS](https://github.com/DimitriFourny/vibeOS)** — the desktop's
  origin: its pure libraries are reused unchanged and its hard rules are
  adopted (zero third-party crates, stable Rust only, `unsafe` confined and
  justified, everything verified in QEMU, light and fast).
- **[Rustux](https://github.com/rustuxdev/Rustux)** — the kernel underneath:
  a from-scratch Linux-ABI replacement kernel in Rust, verified against the
  original C kernel's recorded behavior. RustuxOS is its desktop: the two
  repos evolve in lockstep, and the kernel-side gaps listed above are
  tracked as parallel kernel rungs.
