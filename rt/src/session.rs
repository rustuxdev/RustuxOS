//! The terminal side of the [`crate::tty`] convention: run a program on an input stream, an
//! output stream and a control channel, and drive it — what the GUI terminal, the serial
//! console and a remote shell server do — or run it to completion and keep its output
//! ([`capture`]), what a tool running command lines does.
//!
//! ```text
//!   Session                             child
//!   input()   ──── keys, paste, data ────▶ startup handle 0 (byte stream)
//!   output()  ◀─── program output ──────── startup handle 1 (byte stream)
//!   control() ◀──▶ WINSIZE / INTERRUPT ──▶ startup handle 2 (tty control channel), optional
//! ```
//!
//! * **Event loops**: nothing here blocks. Wait for `READABLE | PEER_CLOSED` on
//!   [`Session::output`], [`Control::SIGNALS`] on [`Session::control`], `TERMINATED` on
//!   [`Session::process`] and, while [`Session::input_blocked`], `WRITABLE` on
//!   [`Session::input`]; then call [`Session::read_output`], [`Session::read_control`],
//!   [`Session::try_status`] or [`Session::flush`].
//! * **Back-pressure**: the kernel queues at most `CHANNEL_QUEUE_MAX` messages per endpoint,
//!   so a program writing faster than the session reads blocks in its `write`.
//!   [`Session::read_output`] reads at most a given byte budget ([`READ_BUDGET`] is a good
//!   one) per call, so a flood costs bounded memory and never starves the caller's loop (the
//!   level-triggered wait brings it back). Input the program does not read is kept (up to
//!   [`INPUT_MAX`]) and sent when its queue has room again ([`Session::flush`]).
//! * **Interrupts** ([`Session::interrupt`]) apply the rule: delivered to a program that
//!   declared CATCH_INTERRUPT, otherwise the program is terminated. Without a control channel
//!   the program is always terminated. A terminal applying a typed Ctrl-C does what a tty's
//!   INTR does: it calls [`Session::discard_pending_input`] first, so the interrupt is never
//!   held back and type-ahead it still holds is dropped (what the program's queue took stays
//!   ahead of it; the shell drops that at its prompt).
//! * **Hang-up**: [`Session::output_closed`] / [`Session::control_closed`] say the program
//!   closed its side; [`Session::try_status`] gives the exit code once it is gone. Dropping
//!   the session closes the streams (the program sees end of input, then `PEER_CLOSED` on
//!   output) but does not kill it: call [`Session::kill`] for that.
//! * Bytes are passed unchanged; a terminal translates output `\n` to `\r\n` ([`onlcr`]).
//!
//! [`Child`] is the same interrupt and window-size logic for a program whose streams the
//! caller arranged itself (a shell's foreground job).

use alloc::vec::Vec;

use vibe_abi::{limits, obj, signals};

use crate::channel::Channel;
use crate::error::{Error, Result};
use crate::handle::{Handle, wait_item, wait_many};
use crate::io::Stream;
use crate::process::{Command, Process};
use crate::sys;
use crate::time::Instant;
use crate::tty::{Control, Notice, WinSize};

/// A good per-call output budget for [`Session::read_output`].
pub const READ_BUDGET: usize = 256 * 1024;
/// Unsent input kept while the program does not read (beyond it, input is dropped).
pub const INPUT_MAX: usize = 64 * 1024;

/// What [`Child::interrupt`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupted {
    /// The program catches interrupts: an INTERRUPT notice was sent.
    Delivered,
    /// The program was terminated (it exits with `vibe_abi::EXIT_KILLED`).
    Killed,
}

/// A running program and the parent's end of its control channel.
#[derive(Debug)]
pub struct Child {
    proc: Process,
    ctl: Option<Control>,
    catches: bool,
    ctl_closed: bool,
    /// The last WINSIZE that could not be sent (queue full), retried by [`Child::flush`].
    winsize: Option<WinSize>,
}

impl Child {
    /// `ctl`: the parent's end of the control channel passed to `proc`, if any.
    pub fn new(proc: Process, ctl: Option<Control>) -> Child {
        Child {
            proc,
            ctl,
            catches: false,
            ctl_closed: false,
            winsize: None,
        }
    }

    pub fn process(&self) -> &Process {
        &self.proc
    }

    /// The control channel (wait on it with [`Control::SIGNALS`]); `None` without one.
    pub fn control(&self) -> Option<&Control> {
        self.ctl.as_ref()
    }

    /// The program closed its control channel (or exited).
    pub fn control_closed(&self) -> bool {
        self.ctl_closed
    }

    /// The program declared CATCH_INTERRUPT.
    pub fn catches_interrupt(&mut self) -> bool {
        self.read_control();
        self.catches
    }

    /// Reads the program's control notices (call when the control channel is readable).
    pub fn read_control(&mut self) {
        let Some(c) = &mut self.ctl else { return };
        if self.ctl_closed {
            return;
        }
        loop {
            match c.try_recv() {
                Ok(Some(Notice::CatchInterrupt(on))) => self.catches = on,
                Ok(Some(_)) => {}
                Ok(None) => return,
                Err(_) => {
                    self.ctl_closed = true;
                    return;
                }
            }
        }
    }

    /// Sends the window size (kept and retried by [`Child::flush`] if the queue is full).
    pub fn set_size(&mut self, ws: WinSize) {
        if let Some(c) = &self.ctl
            && c.send(Notice::WinSize(ws)) == Err(Error::SHOULD_WAIT)
        {
            self.winsize = Some(ws);
        }
    }

    /// A WINSIZE waits for room in the control channel.
    pub fn size_pending(&self) -> bool {
        self.winsize.is_some()
    }

    /// Retries what could not be sent.
    pub fn flush(&mut self) {
        if let Some(ws) = self.winsize.take() {
            self.set_size(ws);
        }
    }

    /// Ctrl-C: delivered to a program that catches it, otherwise the program is terminated.
    pub fn interrupt(&mut self) -> Interrupted {
        self.read_control();
        if self.catches
            && let Some(c) = &self.ctl
            && c.send(Notice::Interrupt).is_ok()
        {
            return Interrupted::Delivered;
        }
        let _ = self.proc.kill();
        Interrupted::Killed
    }

    /// Terminates the program (asynchronously; [`Child::wait`] to know it is gone).
    pub fn kill(&self) {
        let _ = self.proc.kill();
    }

    /// The exit code once the program has exited.
    pub fn try_status(&self) -> Option<i64> {
        self.proc.try_wait().ok().flatten()
    }

    /// Blocks until the program exits; returns its exit code.
    pub fn wait(&self) -> Result<i64> {
        self.proc.wait()
    }

    /// The process alone (the control channel is closed).
    pub fn into_process(self) -> Process {
        self.proc
    }
}

/// A program running on streams this session owns (see the module docs).
pub struct Session {
    child: Child,
    io: Io,
    /// Input waiting for room in the program's queue.
    pending: Vec<u8>,
    /// Close the input once `pending` is sent.
    close_after: bool,
    output_closed: bool,
    buf: Vec<u8>,
}

/// The program's stream ends: either the vibeOS channel pair or one pty master
/// (read = program output, write = program input) for POSIX programs that need
/// a real tty — bash, dash, ncurses apps all refuse interactivity on a pipe.
enum Io {
    Channels {
        input: Option<Channel>,
        output: Channel,
    },
    Pty(Stream),
}

/// `/dev/ptmx` minor that mints a master+slave pair (major 5): open target of
/// [`pty_pair`]. The kernel resolves `dev/pts/N` slave opens itself.
const TIOCGPTN: u64 = 0x80045430;
const TIOCSPTLCK: u64 = 0x40045431;
const TIOCSWINSZ: u64 = 0x5414;

/// Opens a pty pair: nonblocking master + slave raw fd.
fn pty_pair() -> Result<(u64, u64)> {
    use sys::open_flags as f;
    let m = sys::openat(
        sys::AT_FDCWD,
        b"/dev/ptmx\0",
        f::O_RDWR | f::O_CLOEXEC | f::O_NONBLOCK | 0o400, // 0o400 = O_NOCTTY
        0,
    )?;
    let mut n: u32 = 0;
    let unlock: u32 = 0;
    let r = sys::ioctl(m, TIOCGPTN, (&mut n) as *mut u32 as u64)
        .and_then(|_| sys::ioctl(m, TIOCSPTLCK, &unlock as *const u32 as u64));
    if r.is_err() {
        let _ = sys::fd_close(m);
        return Err(r.err().unwrap());
    }
    let path = alloc::format!("/dev/pts/{}\0", n);
    match sys::openat(sys::AT_FDCWD, path.as_bytes(), f::O_RDWR | f::O_CLOEXEC, 0) {
        Ok(s) => Ok((m, s)),
        Err(e) => {
            let _ = sys::fd_close(m);
            Err(e)
        }
    }
}

impl Session {
    /// Starts `cmd` with fresh channels as its streams (startup handles 0 and 1) and, with a
    /// `size`, a control channel (handle 2) whose first notice is that WINSIZE. `cmd` must
    /// not carry handles of its own; see [`Session::spawn_with`].
    pub fn spawn(cmd: Command, size: Option<WinSize>) -> Result<Session> {
        Session::spawn_with(cmd, size, Vec::new())
    }

    /// [`Session::spawn`], passing `extra` handles after the session's (a resource, say).
    pub fn spawn_with(cmd: Command, size: Option<WinSize>, extra: Vec<Handle>) -> Result<Session> {
        // The input is a byte-STREAM conn: the child's stdin is shared with
        // the driver and POSIX programs read() it in any size — seqpacket
        // would drop the surplus of each record past a short read (bash's
        // `read(0, _, 1)` loses every line but its first byte).
        let (input, child_in) = Channel::create_stream()?;
        let (output, child_out) = Channel::create()?;
        let mut cmd = cmd
            .handle(child_in.into_handle())
            .handle(child_out.into_handle());
        let ctl = match size {
            Some(ws) => {
                let (ctl, child_ctl) = Control::pair()?;
                // Before the program runs, so it is the first thing it reads.
                let _ = ctl.send(Notice::WinSize(ws));
                cmd = cmd.handle(child_ctl);
                Some(ctl)
            }
            None => None,
        };
        for h in extra {
            cmd = cmd.handle(h);
        }
        let proc = cmd.spawn()?;
        Ok(Session {
            child: Child::new(proc, ctl),
            io: Io::Channels {
                input: Some(input),
                output,
            },
            pending: Vec::new(),
            close_after: false,
            output_closed: false,
            buf: Vec::with_capacity(4096),
        })
    }

    /// Starts `cmd` on a pty: the slave is its stdin/stdout/stderr (a real tty —
    /// `isatty` answers, termios and WINSIZE ioctls work), the master is the
    /// session's input and output in one. For POSIX programs — a native app
    /// speaks the channel convention and wants [`Session::spawn`].
    pub fn spawn_pty(cmd: Command, size: Option<WinSize>, extra: Vec<Handle>) -> Result<Session> {
        let (m, s) = pty_pair()?;
        if let Some(ws) = size {
            // winsize {u16 row; u16 col; u16 xpixel; u16 ypixel}
            let winsz: [u16; 4] = [ws.rows, ws.cols, ws.width_px, ws.height_px];
            let _ = sys::ioctl(m, TIOCSWINSZ, winsz.as_ptr() as u64);
        }
        // The slave is one stream object passed as all three std streams.
        let sh = crate::handle::register_fd(obj::FILE, s)?;
        let mut cmd = cmd
            .handle_ref(&sh)
            .handle_ref(&sh)
            .stderr_ref(&sh);
        for h in extra {
            cmd = cmd.handle(h);
        }
        let proc = match cmd.spawn() {
            Ok(p) => p,
            Err(e) => {
                let _ = sys::fd_close(m);
                return Err(e);
            }
        };
        let master = Stream::new(crate::handle::register_fd(obj::FILE, m)?)?;
        Ok(Session {
            child: Child::new(proc, None),
            io: Io::Pty(master),
            pending: Vec::new(),
            close_after: false,
            output_closed: false,
            buf: Vec::with_capacity(4096),
        })
    }

    pub fn child(&self) -> &Child {
        &self.child
    }

    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn process(&self) -> &Process {
        self.child.process()
    }

    /// Our end of the program's input (`None` once closed).
    pub fn input(&self) -> Option<&Handle> {
        match &self.io {
            Io::Channels { input, .. } => {
                input.as_ref().map(crate::handle::AsHandle::as_handle)
            }
            Io::Pty(m) => (!self.close_after).then(|| m.handle()),
        }
    }

    /// Our end of the program's output.
    pub fn output(&self) -> &Handle {
        match &self.io {
            Io::Channels { output, .. } => crate::handle::AsHandle::as_handle(output),
            Io::Pty(m) => m.handle(),
        }
    }

    pub fn control(&self) -> Option<&Control> {
        self.child.control()
    }

    /// The program's output stream is closed and drained (it exited, or closed it).
    pub fn output_closed(&self) -> bool {
        self.output_closed
    }

    pub fn control_closed(&self) -> bool {
        self.child.control_closed()
    }

    /// Reads queued program output into `feed`, at most about `budget` bytes (whole
    /// messages); returns the bytes read. Sets [`Session::output_closed`] at the end of the
    /// stream.
    pub fn read_output(&mut self, budget: usize, mut feed: impl FnMut(&[u8])) -> usize {
        let mut total = 0;
        let mut hs = Vec::new();
        while total < budget && !self.output_closed {
            match &mut self.io {
                Io::Channels { output, .. } => match output.read(&mut self.buf, &mut hs) {
                    Ok(()) => {
                        total += self.buf.len();
                        feed(&self.buf);
                    }
                    Err(Error::SHOULD_WAIT) => break,
                    Err(_) => self.output_closed = true,
                },
                Io::Pty(m) => {
                    let fd = match crate::handle::fd_of(m.handle().raw()) {
                        Ok(f) => f,
                        Err(_) => {
                            self.output_closed = true;
                            break;
                        }
                    };
                    self.buf.resize(4096, 0);
                    match sys::fd_read(fd, &mut self.buf) {
                        Ok(0) => self.output_closed = true,
                        Ok(n) => {
                            self.buf.truncate(n);
                            total += n;
                            feed(&self.buf);
                        }
                        Err(Error::SHOULD_WAIT) => break,
                        Err(_) => self.output_closed = true,
                    }
                }
            }
        }
        total
    }

    /// Sends input bytes; what does not fit in the program's queue is kept (up to
    /// [`INPUT_MAX`]) for [`Session::flush`]. Returns the bytes accepted (fewer than
    /// `data.len()` only when the backlog is full; nothing once the input is closed).
    pub fn send(&mut self, data: &[u8]) -> usize {
        if data.is_empty() || self.close_after || !self.input_open() {
            return 0;
        }
        if self.pending.is_empty() {
            let r = match &self.io {
                Io::Channels { input: Some(input), .. } => write_some(input, data),
                Io::Channels { .. } => return data.len(),
                Io::Pty(m) => write_some_fd(crate::handle::fd_of(m.handle().raw()).unwrap_or(u64::MAX), data),
            };
            match r {
                Ok(n) if n == data.len() => return n,
                Ok(n) => return n + self.keep(&data[n..]),
                // The program is gone (or closed its input): nothing to keep.
                Err(_) => return data.len(),
            }
        }
        self.keep(data)
    }

    fn keep(&mut self, data: &[u8]) -> usize {
        let n = data.len().min(INPUT_MAX.saturating_sub(self.pending.len()));
        self.pending.extend_from_slice(&data[..n]);
        n
    }

    /// Drops the input still waiting for room in the program's queue (what a terminal does
    /// with type-ahead on Ctrl-C); bytes already in the program's queue stay. Returns how
    /// many were dropped.
    pub fn discard_pending_input(&mut self) -> usize {
        let n = self.pending.len();
        self.pending.clear();
        if self.close_after
            && let Io::Channels { input, .. } = &mut self.io
        {
            *input = None;
        }
        n
    }

    /// The input side still exists to write to.
    fn input_open(&self) -> bool {
        match &self.io {
            Io::Channels { input, .. } => input.is_some(),
            Io::Pty(_) => !self.close_after,
        }
    }

    /// Closes the channel input end once `pending` is drained (a pty master's
    /// write direction stays — end of input there is the master closing).
    fn retire_input_if_drained(&mut self) {
        if self.close_after && self.pending.is_empty()
            && let Io::Channels { input, .. } = &mut self.io
        {
            *input = None;
        }
    }

    /// Ends the program's input (end of stream) once everything accepted was sent.
    pub fn close_input(&mut self) {
        self.close_after = true;
        if self.pending.is_empty()
            && let Io::Channels { input, .. } = &mut self.io
        {
            *input = None;
        }
    }

    /// True while input or a WINSIZE waits for room: wait for `WRITABLE` on
    /// [`Session::input`], then call [`Session::flush`].
    pub fn input_blocked(&self) -> bool {
        (!self.pending.is_empty() && self.input_open()) || self.child.size_pending()
    }

    /// Retries what could not be sent.
    pub fn flush(&mut self) {
        self.child.flush();
        if !self.pending.is_empty() {
            let r = match &self.io {
                Io::Channels { input: Some(input), .. } => write_some(input, &self.pending),
                Io::Pty(m) => write_some_fd(
                    crate::handle::fd_of(m.handle().raw()).unwrap_or(u64::MAX),
                    &self.pending,
                ),
                Io::Channels { .. } => Err(Error::PEER_CLOSED),
            };
            match r {
                Ok(n) => {
                    self.pending.drain(..n);
                }
                Err(_) => self.pending.clear(),
            }
        }
        self.retire_input_if_drained();
    }

    pub fn set_size(&mut self, ws: WinSize) {
        match &self.io {
            Io::Channels { .. } => self.child.set_size(ws),
            Io::Pty(m) => {
                if let Ok(fd) = crate::handle::fd_of(m.handle().raw()) {
                    let winsz: [u16; 4] = [ws.rows, ws.cols, ws.width_px, ws.height_px];
                    let _ = sys::ioctl(fd, TIOCSWINSZ, winsz.as_ptr() as u64);
                }
            }
        }
    }

    pub fn read_control(&mut self) {
        self.child.read_control();
    }

    /// Ctrl-C (see [`Child::interrupt`]). A pty session has no control channel:
    /// INTR is the byte a tty's line discipline turns into SIGINT — and with the
    /// kernel's raw pty rings it reaches a raw-mode reader (readline aborts the
    /// line, vi suspends) — written to the master, never a kill.
    pub fn interrupt(&mut self) -> Interrupted {
        if let Io::Pty(m) = &self.io
            && let Ok(fd) = crate::handle::fd_of(m.handle().raw())
        {
            let _ = sys::fd_write(fd, b"\x03");
            return Interrupted::Delivered;
        }
        self.child.interrupt()
    }

    pub fn kill(&self) {
        self.child.kill();
    }

    pub fn try_status(&self) -> Option<i64> {
        self.child.try_status()
    }

    pub fn wait(&self) -> Result<i64> {
        self.child.wait()
    }
}

/// Writes as much of `data` as the queue takes, in messages of at most `MSG_BYTES_MAX`;
/// returns the bytes written. Errors other than a full queue (`PEER_CLOSED`) are returned
/// only if nothing was written.
fn write_some(ch: &Channel, data: &[u8]) -> Result<usize> {
    let fd = crate::handle::fd_of(crate::handle::AsHandle::as_handle(ch).raw())?;
    let mut done = 0;
    while done < data.len() {
        // A bare seqpacket record, no channel envelope: the child's stdin is a byte
        // stream — a POSIX program reads it with plain read() and must not see the
        // envelope's header bytes. 2048 matches the wire's RECORD_CAP pipelining.
        let n = (data.len() - done).min(2048);
        match sys::sendto(
            fd,
            data[done..].as_ptr() as u64,
            n as u64,
            sys::MSG_DONTWAIT,
            0,
            0,
        ) {
            // Stream conns take a partial write; seqpacket is all-or-nothing.
            Ok(k) => done += k as usize,
            Err(e) => {
                if matches!(e, Error::SHOULD_WAIT) || done != 0 {
                    break;
                }
                return Err(e);
            }
        }
    }
    Ok(done)
}

/// The raw-fd sibling of [`write_some`] (pty master): nonblocking `write(2)`
/// until SHOULD_WAIT, error, or `data` drained.
fn write_some_fd(fd: u64, data: &[u8]) -> Result<usize> {
    if fd == u64::MAX {
        return Err(Error::BAD_HANDLE);
    }
    let mut done = 0;
    while done < data.len() {
        match sys::fd_write(fd, &data[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(Error::SHOULD_WAIT) => break,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
    }
    Ok(done)
}

/// `\n` → `\r\n` (the output translation a tty layer does), into `out` (cleared first).
pub fn onlcr(src: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(src.len() + src.len() / 16);
    let mut rest = src;
    while let Some(i) = rest.iter().position(|&b| b == b'\n') {
        out.extend_from_slice(&rest[..i]);
        out.extend_from_slice(b"\r\n");
        rest = &rest[i + 1..];
    }
    out.extend_from_slice(rest);
}

/// What [`capture`] collected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capture {
    /// The program's output (one stream: everything it wrote), at most `max_output` bytes.
    pub output: Vec<u8>,
    /// The program wrote more than `max_output` bytes (the rest was read and dropped).
    pub truncated: bool,
    /// The exit code (`vibe_abi::EXIT_KILLED` if the deadline killed it).
    pub code: i64,
    /// The deadline passed and the program was killed.
    pub timed_out: bool,
}

/// Runs `cmd` to completion, non-interactively: its input is `input` then end of stream,
/// its output is collected up to `max_output` bytes, it has no control channel (it is not
/// in a terminal) and no error stream (its messages are in the output, in order). At
/// `deadline` it is killed. Returns when the program has exited, with
/// what it wrote until then (output still held by a background process it started is not
/// waited for). `cmd` must not carry handles of its own. Errors: those of spawning.
pub fn capture(
    cmd: Command,
    input: &[u8],
    max_output: usize,
    deadline: Option<Instant>,
) -> Result<Capture> {
    let mut s = Session::spawn(cmd, None)?;
    let mut cap = Capture::default();
    let mut rest = input;
    let keep = |b: &[u8], cap: &mut Capture| {
        let room = max_output - cap.output.len();
        if b.len() > room {
            cap.truncated = true;
        }
        cap.output.extend_from_slice(&b[..b.len().min(room)]);
    };
    loop {
        if let Io::Channels { input: Some(i), .. } = &s.io {
            match write_some(i, rest) {
                Ok(n) => rest = &rest[n..],
                Err(_) => rest = &[],
            }
            if rest.is_empty()
                && let Io::Channels { input, .. } = &mut s.io
            {
                *input = None;
            }
        }
        s.read_output(READ_BUDGET, |b| keep(b, &mut cap));
        // (A program that keeps the output readable keeps the wait from timing out.)
        let late = deadline.is_some_and(|d| Instant::now() >= d);
        let mut items = [
            wait_item(s.process(), signals::TERMINATED),
            wait_item(s.output(), signals::READABLE | signals::PEER_CLOSED),
            wait_item(s.output(), 0),
        ];
        let mut n = 1;
        if !s.output_closed {
            n = 2;
        }
        if let Some(i) = s.input() {
            items[n] = wait_item(i, signals::WRITABLE | signals::PEER_CLOSED);
            n += 1;
        }
        match if late {
            Err(Error::TIMED_OUT)
        } else {
            wait_many(&mut items[..n], deadline)
        } {
            Ok(_) => {}
            Err(Error::TIMED_OUT) => {
                s.kill();
                cap.timed_out = true;
                cap.code = s.wait()?;
                break;
            }
            Err(e) => {
                s.kill();
                let _ = s.wait();
                return Err(e);
            }
        }
        if items[0].observed & signals::TERMINATED != 0 {
            cap.code = s.wait()?;
            break;
        }
    }
    // Everything the program wrote is queued by now (bounded: a background process it
    // started may still be writing).
    let queued = limits::CHANNEL_QUEUE_MAX * limits::MSG_BYTES_MAX;
    s.read_output(queued, |b| keep(b, &mut cap));
    Ok(cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onlcr_translates_every_newline() {
        let mut out = Vec::new();
        onlcr(b"a\nb\n\nc", &mut out);
        assert_eq!(out, b"a\r\nb\r\n\r\nc");
        onlcr(b"", &mut out);
        assert!(out.is_empty());
    }
}
