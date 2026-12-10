//! Processes: spawning, waiting, killing, exiting.
//!
//! The vibeOS spawn passes a blob (arguments + environment) and a list of handles to the
//! kernel. Here spawn is `fork` + `execve`: the child inherits the passing fds at the same
//! numbers, finds their slots in the startup record memfd (`crate::start`), and gets real
//! `argv`/`envp` mirroring the blob — so a Debian program spawned by a vibe shell sees proper
//! POSIX standard streams and environment, and a vibe program sees its blob either way.
//!
//! Standard streams: startup slots 0 and 1 (input/output) and the declared error stream are
//! also wired to the child's fds 0, 1 and 2. Everything else the runtime opens is CLOEXEC, so
//! only what a `Command` passes crosses the exec.

use alloc::vec::Vec;

use vibe_abi::{CPU_ANY, info, obj, rights, signals};

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle, backing_of, object_info};
use crate::sys;
use crate::time::Instant;

pub use crate::start::{
    args, args_blob, pid, startup_handle_count, startup_handle_rights, startup_handle_type,
    take_startup_handle, take_startup_handle_of_type,
};

/// The most bytes arguments and environment may take in a [`Command`]: `limits::ARGS_MAX`
/// less the room an error stream's declaration needs, kept whether or not there is one.
pub const ARGS_ROOM: usize = vibe_abi::limits::ARGS_MAX - crate::env::DECL_ROOM;

/// The error stream this process was started with ([`Command::stderr`]), if any: the
/// startup handle its parent declared as such (never guessed from types or rights).
pub fn take_stderr() -> Option<Handle> {
    take_startup_handle(stderr_index()?)
}

/// The startup index of the declared error stream, taken or not (lookups of other
/// optional startup handles skip it).
pub fn stderr_index() -> Option<usize> {
    crate::env::declared("stderr")
}

/// Ends the calling process (all threads) with `code`.
pub fn exit(code: i64) -> ! {
    sys::exit(code)
}

/// A child process.
#[derive(Debug)]
pub struct Process(Handle);

impl Process {
    pub fn from_handle(h: Handle) -> Self {
        Process(h)
    }

    /// The underlying handle (the raw-syscall surface returns it as a raw value).
    pub fn handle(&self) -> &Handle {
        &self.0
    }

    pub fn info(&self) -> Result<vibe_abi::ProcInfo> {
        object_info(self.0.raw(), info::PROCESS)
    }

    pub fn pid(&self) -> u64 {
        match backing_of(self.0.raw()) {
            Ok((obj::PROCESS, Backing::Fd { aux, .. })) => aux,
            _ => 0,
        }
    }

    /// Blocks until the process exits; returns its exit code.
    pub fn wait(&self) -> Result<i64> {
        self.wait_deadline(None)
    }

    pub fn wait_deadline(&self, deadline: Option<Instant>) -> Result<i64> {
        self.0.wait(signals::TERMINATED, deadline)?;
        self.exit_code().ok_or(Error::IO)
    }

    /// Exit code if it has exited.
    pub fn try_wait(&self) -> Result<Option<i64>> {
        let s = self.0.signals()?;
        if s & signals::TERMINATED != 0 {
            Ok(Some(self.exit_code().unwrap_or(0)))
        } else {
            Ok(None)
        }
    }

    /// Reaps the child and decodes its exit status. Repeated calls after a successful reap
    /// fail in the kernel (ECHILD) — treat an already-reaped child as exited with 0.
    fn exit_code(&self) -> Option<i64> {
        let pid = self.pid();
        if pid == 0 {
            return None;
        }
        let mut status: u32 = 0;
        let r = sys::wait4(
            pid,
            &mut status as *mut u32 as u64,
            sys::wait::WNOHANG,
            0,
        );
        match r {
            Ok(0) => None, // still running (pidfd said readable — race; caller retries)
            Ok(_) => Some(decode_status(status)),
            Err(Error::NOT_FOUND) => Some(0), // already reaped
            Err(_) => None,
        }
    }

    /// Terminates it (asynchronously; `wait` to know it is gone).
    pub fn kill(&self) -> Result<()> {
        let pid = self.pid();
        if pid == 0 {
            return Err(Error::BAD_HANDLE);
        }
        sys::kill(pid, 9).map(|_| ())
    }

    /// Opens the live process `pid`. The `resource` argument exists for source compatibility
    /// with vibeOS; on Linux any process may signal/observe same-user processes, so it is
    /// unused (a documented weakening of the vibeOS authority model).
    pub fn open(_resource: &Handle, pid: u64, _rights: u32) -> Result<Process> {
        let pidfd = sys::pidfd_open(pid)?;
        let h = crate::handle::register(
            obj::PROCESS,
            Backing::Fd {
                fd: pidfd,
                aux: pid,
            },
        )?;
        Ok(Process(h))
    }
}

/// Decodes a Linux wait status into the vibeOS exit-code convention: the exit code for a
/// normal exit, 128 + signal for a signal death (the POSIX shell convention).
fn decode_status(status: u32) -> i64 {
    if status & 0x7f == 0 {
        // exited normally: code in bits 8..15
        ((status >> 8) & 0xff) as i64
    } else {
        (128 + (status & 0x7f)) as i64
    }
}

impl AsHandle for Process {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}

/// Builder for spawning a program from the filesystem.
///
/// The child inherits this process's environment (working directory and variables, see
/// [`crate::env`]) with the changes made by [`Command::current_dir`], [`Command::env`],
/// [`Command::env_remove`] and [`Command::env_clear`].
pub struct Command<'a> {
    path: &'a str,
    args: Vec<u8>,
    handles: Vec<Handle>,
    /// Handles passed by reference ([`Command::handle_ref`]): their raw values ride in
    /// the startup record, but the caller keeps ownership (and the fd). Our spawn never
    /// consumes a parent's handle — the child gets its own staged duplicate — so a
    /// pipeline stage can share the shell's pipe fds without doubling them.
    handle_refs: Vec<u32>,
    name: &'a str,
    cpu: u32,
    env: crate::env::Changes,
    /// The error stream ([`Command::stderr`]), moved in after the other handles.
    stderr: Option<Handle>,
    stderr_ref: Option<u32>,
    /// An argument equal to the environment marker, or holding a NUL (the separator of the
    /// startup blob), was given: refused at spawn rather than silently split.
    bad_arg: bool,
}

impl<'a> Command<'a> {
    /// `argv[0]` is set to the last path component. `path` must be absolute (resolve a
    /// relative one with [`crate::env::absolute`]).
    pub fn new(path: &'a str) -> Self {
        let base = path.rsplit('/').next().unwrap_or(path);
        Self {
            path,
            args: Vec::from(base.as_bytes()),
            handles: Vec::new(),
            handle_refs: Vec::new(),
            name: "",
            cpu: CPU_ANY,
            env: crate::env::Changes::default(),
            stderr: None,
            stderr_ref: None,
            bad_arg: false,
        }
    }

    pub fn arg(mut self, a: &str) -> Self {
        self.bad_arg |= a.as_bytes() == crate::env::MARK || a.contains('\0');
        self.args.push(0);
        self.args.extend_from_slice(a.as_bytes());
        self
    }

    /// The child's working directory (relative: against ours).
    pub fn current_dir(mut self, dir: &str) -> Self {
        self.env.cwd = Some(alloc::string::String::from(dir));
        self
    }

    /// Sets a variable in the child's environment.
    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.env_op(key, Some(value));
        self
    }

    /// Removes a variable from the child's environment.
    pub fn env_remove(mut self, key: &str) -> Self {
        self.env_op(key, None);
        self
    }

    /// The child starts with no variables (except those set afterwards with [`Command::env`]);
    /// the working directory is still passed.
    pub fn env_clear(mut self) -> Self {
        self.env.clear = true;
        self.env.vars.clear();
        self
    }

    fn env_op(&mut self, key: &str, value: Option<&str>) {
        use alloc::string::String;
        self.env.vars.retain(|(k, _)| k != key);
        self.env
            .vars
            .push((String::from(key), value.map(String::from)));
    }

    pub fn args<'b>(mut self, it: impl IntoIterator<Item = &'b str>) -> Self {
        for a in it {
            self = self.arg(a);
        }
        self
    }

    /// Moves `h` into the child (its startup handle number = order of `handle` calls).
    pub fn handle(mut self, h: Handle) -> Self {
        self.handles.push(h);
        self
    }

    /// Passes `h` by reference: the child gets its own duplicate, the caller keeps the
    /// handle (and its fd). Same startup-handle order as [`Command::handle`].
    pub fn handle_ref(mut self, h: &Handle) -> Self {
        self.handle_refs.push(h.raw());
        self
    }

    /// Moves `h` into the child as its **error stream**: the startup handle after all the
    /// others (whenever this is called), its index declared in the startup blob
    /// ([`crate::env`]), where the child's [`take_stderr`] finds it.
    pub fn stderr(mut self, h: Handle) -> Self {
        self.stderr = Some(h);
        self
    }

    /// [`Command::stderr`] by reference (the caller keeps the handle).
    pub fn stderr_ref(mut self, h: &Handle) -> Self {
        self.stderr_ref = Some(h.raw());
        self
    }

    pub fn name(mut self, n: &'a str) -> Self {
        self.name = n;
        self
    }

    /// Pins the main thread to `cpu`. Accepted for compatibility; Linux schedules threads
    /// across all CPUs and vibeOS pinning has no syscall used here yet.
    pub fn cpu(mut self, cpu: u32) -> Self {
        self.cpu = cpu;
        self
    }

    /// Checks what [`Command::spawn`] refuses.
    fn validate(&self) -> Result<()> {
        let bad_env = self.env.vars.iter().any(|(k, v)| {
            k.is_empty() || k.contains(['=', '\0']) || v.as_ref().is_some_and(|v| v.contains('\0'))
        });
        let bad_cwd = self.env.cwd.as_ref().is_some_and(|d| d.contains('\0'));
        if self.bad_arg || bad_env || bad_cwd {
            return Err(crate::Error::INVALID);
        }
        Ok(())
    }

    /// Starts the program. See the module docs for the mechanism.
    pub fn spawn(mut self) -> Result<Process> {
        self.validate()?;
        crate::env::encode_for_child(&self.env, &mut self.args);
        if self.args.len() > ARGS_ROOM {
            return Err(crate::Error::TOO_BIG);
        }
        // By-ref handles join the owned ones as raw values: our spawn never consumes a
        // parent's handle (the child gets its own staged duplicate), so only the raw
        // value matters. Owned Handles drop at the end of this scope — after the fork —
        // exactly like before; by-ref ones stay with the caller.
        let mut raws = core::mem::take(&mut self.handle_refs);
        for h in &self.handles {
            raws.push(h.raw());
        }
        if let Some(h) = self.stderr.take() {
            crate::env::declare(&mut self.args, "stderr", raws.len());
            raws.push(h.raw());
        } else if let Some(r) = self.stderr_ref.take() {
            crate::env::declare(&mut self.args, "stderr", raws.len());
            raws.push(r);
        }
        spawn_linux(&self.path, &self.args, &raws, &self.env)
    }
}

/// The raw vibeOS `process_spawn` shape: path + blob + handles (raw values owned by the
/// caller for the duration of the call). The blob's first element is argv[0].
pub fn spawn_raw(path: &str, blob: &[u8], handles: &[crate::handle::Handle]) -> Result<Process> {
    // SAFETY: the raw values are the caller's live handles, consumed by the spawn (the
    // child gets its own staged duplicates; the parent's close when `handles` drops).
    let hs: Vec<crate::handle::Handle> = handles
        .iter()
        .map(|h| unsafe { crate::handle::Handle::from_raw(h.raw()) })
        .collect();
    let mut args: Vec<u8> = Vec::from(blob);
    let path_owned: alloc::string::String = alloc::string::String::from(path);
    let r = spawn_linux(&path_owned, &args, &hs.iter().map(|h| h.raw()).collect::<Vec<u32>>(), &crate::env::Changes::default());
    core::mem::forget(hs);
    r
}

/// Staging minimum: every passed fd is re-duplicated in the parent to a free fd at or
/// above this number. Because staged copies are always >= 3 and the only forced target
/// numbers are the standard streams (0, 1, 2), no staged source can ever collide with a
/// move target — the child's renumbering is conflict-free by construction, and fd numbers
/// stay inside the kernel's small per-process fd table (no fixed high staging base).
const STAGE_MIN: u64 = 3;

fn write_all_fd(fd: u64, mut buf: &[u8]) -> Result<()> {
    while !buf.is_empty() {
        let n = sys::fd_write(fd, buf)?;
        if n == 0 {
            return Err(Error::IO);
        }
        buf = &buf[n..];
    }
    Ok(())
}

fn spawn_linux(
    path: &str,
    blob: &[u8],
    handles: &[u32],
    env_changes: &crate::env::Changes,
) -> Result<Process> {
    // Kernel MAX_FDS is 16: slots land at fd 3+slot, so slot 12 is the last that fits.
    // (If the kernel raises MAX_FDS this cap can move with it.)
    if handles.len() > 12 {
        return Err(Error::LIMIT);
    }
    // ---- collect the pass-downs ----
    let mut entries: Vec<crate::start::RecordEntry> = Vec::new();
    let mut staged: Vec<(u64, u64)> = Vec::new(); // (staged fd in child, final target)
    let mut stage_close: Vec<u64> = Vec::new(); // parent copies to close after the fork
    let stderr_slot = crate::env::declared_in(blob, "stderr");
    for (slot, h) in handles.iter().enumerate() {
        let (obj_type, backing) = backing_of(*h)?;
        // Only the standard streams need fixed numbers: slot 0 -> fd 0, slot 1 -> fd 1,
        // the declared error stream -> fd 2. Every other handle keeps whatever staged
        // number it lands on (always >= 3), which the record simply declares.
        let stdio_target = match slot {
            0 => Some(0u64),
            1 => Some(1u64),
            s if Some(s) == stderr_slot => Some(2u64),
            _ => None,
        };
        // A channel that cannot be read is a capability, never a stream — connector
        // duplicates are exactly TRANSFER|WRITE|WAIT. It must not displace an
        // inherited stdio fd: println!/fd_write(1) onto a seqpacket channel whose
        // peer never drains is a blocking UnixSend that wedges the whole process
        // (the initctl cap landing on the compositor's fd 1 did exactly that). It
        // keeps its staged number; the record names it to the child either way.
        let stdio_target = stdio_target.filter(|_| {
            obj_type != obj::CHANNEL || crate::handle::has_rights(*h, rights::READ)
        });
        match backing {
            Backing::Fd { fd, aux } => {
                // Duplicate to a fresh non-CLOEXEC fd >= STAGE_MIN. F_DUPFD leaves CLOEXEC
                // clear on the new fd, which is exactly what must survive the exec. Staged
                // copies are never at 0/1/2, so the stdio moves below can never clobber
                // another pass-down — no renumbering conflicts exist by construction.
                let sfd = sys::fcntl(fd, sys::fcntl::F_DUPFD, STAGE_MIN)?;
                let final_fd = match stdio_target {
                    Some(t) => {
                        staged.push((sfd, t));
                        t
                    }
                    None => sfd,
                };
                stage_close.push(sfd);
                entries.push(crate::start::RecordEntry {
                    fd: final_fd as u32,
                    obj_type,
                    aux0: aux,
                    aux1: 0,
                    aux2: 0,
                });
            }
            Backing::VmoLocal { ptr, len } => {
                // Memory objects do not survive exec; the child reads the memory of this
                // (parent) process through process_vm_readv, like the compositor does.
                entries.push(crate::start::RecordEntry {
                    fd: 0,
                    obj_type: obj::VMO,
                    aux0: ptr as u64,
                    aux1: len as u64,
                    aux2: pid(),
                });
            }
            Backing::VmoRemote { pid: rp, addr, len } => {
                entries.push(crate::start::RecordEntry {
                    fd: 0,
                    obj_type: obj::VMO,
                    aux0: addr,
                    aux1: len,
                    aux2: rp,
                });
            }
            Backing::Free => return Err(Error::BAD_HANDLE),
        }
    }

    // ---- build the record memfd ----
    let mfd = sys::memfd_create(b"vibe-startup")?;
    let hdr = crate::start::RecordHeader {
        magic: crate::start::RECORD_MAGIC,
        version: crate::start::RECORD_VERSION,
        count: entries.len() as u32,
        blob_len: blob.len() as u32,
    };
    let hdr_bytes = unsafe {
        core::slice::from_raw_parts(&hdr as *const _ as *const u8, core::mem::size_of_val(&hdr))
    };
    write_all_fd(mfd, hdr_bytes)?;
    for e in &entries {
        let eb = unsafe {
            core::slice::from_raw_parts(e as *const _ as *const u8, core::mem::size_of_val(e))
        };
        write_all_fd(mfd, eb)?;
    }
    write_all_fd(mfd, blob)?;
    // Stage the record fd like the others (non-CLOEXEC, above the stdio range).
    let rec_fd = sys::fcntl(mfd, sys::fcntl::F_DUPFD, STAGE_MIN)?;
    stage_close.push(rec_fd);
    let _ = sys::fd_close(mfd);

    // ---- native argv: the blob arguments verbatim (already NUL-separated) ----
    let arg_bytes = crate::env::split_blob(blob).0;
    let mut argv_data: Vec<u8> = Vec::from(arg_bytes);
    argv_data.push(0);

    // ---- native envp: the blob variables + the record fd variable ----
    let mut envp_data: Vec<u8> = Vec::new();
    let mut envp_count = 0usize;
    if let Some(env) = crate::env::split_blob(blob).1 {
        let (vars_part, _) = crate::env::split_decls(env);
        let mut it = vars_part.split(|&b| b == 0);
        let _cwd_element = it.next(); // element 0 is the cwd, not a variable
        for v in it {
            if v.is_empty() {
                continue;
            }
            envp_data.extend_from_slice(v);
            envp_data.push(0);
            envp_count += 1;
        }
    }
    let fdvar = alloc::format!("{}={}", crate::start::STARTUP_FD_VAR, rec_fd);
    envp_data.extend_from_slice(fdvar.as_bytes());
    envp_data.push(0);
    envp_count += 1;

    // child kernel-level working directory (a Debian child resolves paths against it)
    let cwd_bytes: Vec<u8> = {
        let c = crate::env::child_cwd(env_changes);
        let mut v = c.into_bytes();
        v.push(0);
        v
    };

    let mut path_bytes = Vec::from(path.as_bytes());
    path_bytes.push(0);

    // The fds the child must keep beyond the record: every entry's final fd.
    // (The stdio ones are below 3 and never swept anyway; the pass-downs at
    // their staged numbers are exactly what the sweep must not close.)
    let mut keep: Vec<u64> = entries.iter().filter(|e| e.obj_type != obj::VMO).map(|e| e.fd as u64).collect();

    // ---- fork ----
    let child = sys::fork()?;
    if child == 0 {
        child_exec(
            rec_fd,
            &staged,
            &keep,
            &path_bytes,
            &argv_data,
            &envp_data,
            envp_count,
            &cwd_bytes,
        );
    }

    // ---- parent ----
    for fd in stage_close {
        let _ = sys::fd_close(fd);
    }

    // The command's handles drop when `self` does: the parent's copies close, leaving the
    // child's — vibeOS move semantics.
    let pidfd = sys::pidfd_open(child)?;
    let h = crate::handle::register(
        obj::PROCESS,
        Backing::Fd {
            fd: pidfd,
            aux: child,
        },
    )?;
    Ok(Process(h))
}

/// Child-side pre-exec setup. Only raw syscalls — allocation and locking are unsafe after
/// fork in a threaded process. Never returns: either execs or exits.
fn child_exec(
    rec_fd: u64,
    staged: &[(u64, u64)],
    keep: &[u64],
    path: &[u8],
    argv_data: &[u8],
    envp_data: &[u8],
    envp_count: usize,
    cwd: &[u8],
) -> ! {
    // SAFETY: every pointer passed to the kernel is valid in the child (fork copied the
    // parent's memory); no allocation, no locking, no shared mutable state.
    unsafe {
        for &(src, target) in staged {
            if src != target {
                sys::raw_syscall(sys::nr::DUP3, src, target, 0, 0, 0, 0);
                sys::raw_syscall(sys::nr::CLOSE, src, 0, 0, 0, 0, 0);
            }
        }
        // fd hygiene: fork inherits every parent fd, but vibeOS spawn passes only
        // the staged handles — and with the kernel's MAX_FDS=16 a pipeline of
        // children holding copies of every pipe end exhausts the table instantly
        // ("prog: LIMIT" at spawn). Close everything that is not a staged target
        // or the startup record. Stdio below 3 is either staged or intentionally
        // inherited (the serial console), so the sweep starts at 3.
        let mut fd = 3u64;
        while fd < 16 {
            if fd != rec_fd && !keep.contains(&fd) && !staged.iter().any(|&(_, t)| t == fd) {
                sys::raw_syscall(sys::nr::CLOSE, fd, 0, 0, 0, 0, 0);
            }
            fd += 1;
        }
        let _ = rec_fd; // already at its final number; survives exec (non-CLOEXEC)
        if cwd.len() > 1 {
            sys::raw_syscall(sys::nr::CHDIR, cwd.as_ptr() as u64, 0, 0, 0, 0, 0);
        }
        // argv/envp pointer arrays on the child stack, pointing into the inherited data —
        // execve copies both the pointers and the strings before any memory reuse.
        let mut argv: [u64; 64] = [0; 64];
        let mut n = 0usize;
        let mut off = 0usize;
        let args_end = argv_data.len().saturating_sub(1); // trailing NUL we appended
        while n < 63 && off < args_end {
            argv[n] = argv_data.as_ptr() as u64 + off as u64;
            n += 1;
            while off < argv_data.len() && argv_data[off] != 0 {
                off += 1;
            }
            off += 1;
        }
        let mut envp: [u64; 256] = [0; 256];
        let mut m = 0usize;
        let mut eoff = 0usize;
        while m < envp_count.min(255) && eoff < envp_data.len() {
            envp[m] = envp_data.as_ptr() as u64 + eoff as u64;
            m += 1;
            while eoff < envp_data.len() && envp_data[eoff] != 0 {
                eoff += 1;
            }
            eoff += 1;
        }
        sys::raw_syscall(
            sys::nr::EXECVE,
            path.as_ptr() as u64,
            argv.as_ptr() as u64,
            envp.as_ptr() as u64,
            0,
            0,
            0,
        );
        // exec failed: exit 127 like a shell does.
        sys::raw_syscall(sys::nr::EXIT_GROUP, 127, 0, 0, 0, 0, 0);
        core::hint::unreachable_unchecked()
    }
}
