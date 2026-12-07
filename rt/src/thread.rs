//! Threads.
//!
//! A vibeOS thread is a kernel object started on a trampoline. Linux `clone` instead resumes
//! the child at the same instruction as the parent, so a small assembly shim does the real
//! work: the parent writes the entry point and argument at the top of the child's stack, and
//! the child pops them into place. Joining is signalled through an `eventfd` the trampoline
//! writes on exit, which keeps the `AsHandle`/`wait(TERMINATED)` shape of the vibeOS API.
//!
//! Stacks are freed when the `JoinHandle` joins; a thread that is never joined keeps its
//! (lazily committed) stack — 256 KiB of address space, pages only as touched.

use alloc::boxed::Box;
use alloc::sync::Arc;

use vibe_abi::signals;

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle};
use crate::sync::Mutex;
use crate::sys;

pub use crate::time::sleep;

/// Default stack size of spawned threads (committed lazily).
pub const DEFAULT_STACK: usize = 256 * 1024;

const CLONE_VM: u64 = 0x100;
const CLONE_FS: u64 = 0x200;
const CLONE_FILES: u64 = 0x400;
const CLONE_SIGHAND: u64 = 0x800;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_SYSVSEM: u64 = 0x40000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const THREAD_FLAGS: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_THREAD
    | CLONE_SYSVSEM
    | CLONE_CHILD_CLEARTID;

struct Packet<T> {
    result: Mutex<Option<T>>,
}

/// Live threads of this process, main included — the port enforces vibeOS's
/// THREADS_PER_PROCESS in userspace (Linux would only fail clone far above it).
static THREAD_COUNT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

/// Owned permission to join a thread.
pub struct JoinHandle<T> {
    handle: Handle,
    packet: Arc<Packet<T>>,
    stack: usize,
    stack_size: usize,
    ctid: *mut u32,
    cpu: u32,
}

impl<T> JoinHandle<T> {
    /// Waits for the thread to finish and returns its result.
    pub fn join(self) -> Result<T> {
        self.handle.wait(signals::TERMINATED | signals::READABLE, None)?;
        // The event says the result is written; the clear-tid futex says the thread is
        // truly gone — only then is unmapping its stack safe.
        // SAFETY: ctid is a valid u32 until we free it below; the kernel zeroes it on exit.
        // PORT: bounded waits, never an infinite futex block — the post-BKL kernel
        // racily tears down the whole thread group when the leader is blocked in a
        // futex wait at the moment a sibling thread exits (pid-1-exit(0) kills).
        // A short bounded wait re-checks the cell often enough that the join cost
        // is unchanged in the common case (the ctid is usually already zero when
        // the eventfd wait returns, so the loop body rarely runs at all).
        unsafe {
            while core::ptr::read_volatile(self.ctid) != 0 {
                let _ = sys::futex_wait(self.ctid, 1, sys::clock_get() + 2_000_000);
            }
        }
        let r = self.packet.result.lock().take().ok_or(Error::BAD_STATE)?;
        let _ = sys::munmap(self.stack as *mut u8, self.stack_size);
        // SAFETY: the thread is gone; nobody else references the ctid cell.
        drop(unsafe { Box::from_raw(self.ctid) });
        Ok(r)
    }

    /// The thread's kernel tid, if it was recorded (0 when unknown — informational only).
    pub fn tid(&self) -> u64 {
        0
    }

    /// A snapshot of the thread's state. Linux has no thread-info syscall for arbitrary
    /// threads, so the port derives it: `cpu` is the requested pin (the hint is a no-op
    /// here), `state` is `EXITED` once the kernel has cleared the ctid futex cell.
    pub fn info(&self) -> Result<vibe_abi::ThreadInfo> {
        // SAFETY: ctid is a valid u32 for the thread's lifetime (freed in join after exit).
        let exited = unsafe { core::ptr::read_volatile(self.ctid) } == 0;
        Ok(vibe_abi::ThreadInfo {
            tid: self.tid(),
            pid: crate::process::pid(),
            name: [0; 32],
            state: if exited {
                vibe_abi::state::EXITED
            } else {
                vibe_abi::state::RUNNING
            },
            cpu: self.cpu,
            cpu_ns: 0,
            exit_code: 0,
        })
    }
}

impl<T> AsHandle for JoinHandle<T> {
    fn as_handle(&self) -> &Handle {
        &self.handle
    }
}

/// Thread configuration.
pub struct Builder {
    stack_size: usize,
    cpu: u32,
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

impl Builder {
    pub fn new() -> Self {
        Self {
            stack_size: DEFAULT_STACK,
            cpu: 0,
        }
    }

    pub fn stack_size(mut self, s: usize) -> Self {
        self.stack_size = s.next_multiple_of(4096).max(4096 * 4);
        self
    }

    /// Pins the thread to `cpu`. Accepted for source compatibility; affinity is not applied
    /// yet (the scheduler placement hint is a no-op on Linux for now).
    pub fn cpu(mut self, cpu: u32) -> Self {
        self.cpu = cpu;
        self
    }

    pub fn spawn<F, T>(self, f: F) -> Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let size = self.stack_size;
        let cpu = self.cpu;
        let cur = THREAD_COUNT.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        if cur + 1 > vibe_abi::limits::THREADS_PER_PROCESS {
            THREAD_COUNT.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
            return Err(Error::LIMIT);
        }
        let stack = match sys::mmap_anon(size) {
            Ok(s) => s as usize,
            Err(e) => {
                THREAD_COUNT.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
                return Err(e);
            }
        };
        let packet = Arc::new(Packet {
            result: Mutex::new(None),
        });
        // Completion signal: the trampoline writes one u64 when the thread exits.
        let efd = sys::eventfd(0, 0o2000000)?; // EFD_CLOEXEC
        let ctid: Box<u32> = Box::new(1);
        let ctid_ptr = Box::into_raw(ctid);
        let start: Box<Start<F, T>> = Box::new(Start {
            f,
            packet: packet.clone(),
            efd,
            ctid: ctid_ptr,
        });
        let arg = Box::into_raw(start);
        // The child stack top: entry trampoline first pops the fn, then the argument.
        let top = (stack + size) & !15;
        // SAFETY: writing two words inside the fresh stack mapping.
        unsafe {
            let sp = (top - 16) as *mut u64;
            sp.write(thread_shim::<F, T> as *const () as usize as u64);
            sp.add(1).write(arg as u64);
        }
        let sp = (top - 16) as u64;
        match clone_start(THREAD_FLAGS, sp, ctid_ptr) {
            Ok(_tid) => {
                let handle = crate::handle::register(
                    vibe_abi::obj::THREAD,
                    Backing::Fd { fd: efd, aux: 0 },
                )?;
                Ok(JoinHandle {
                    handle,
                    packet,
                    stack,
                    stack_size: size,
                    ctid: ctid_ptr,
                    cpu,
                })
            }
            Err(e) => {
                THREAD_COUNT.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
                // SAFETY: the thread was not created, so we still own both boxes.
                drop(unsafe { Box::from_raw(arg) });
                drop(unsafe { Box::from_raw(ctid_ptr) });
                let _ = sys::munmap(stack as *mut u8, size);
                let _ = sys::fd_close(efd);
                Err(e)
            }
        }
    }
}

/// The raw vibeOS `thread_create` shape: run `entry(arg)` on the caller-provided stack.
/// The child pops the entry point and argument from the stack top, like the closure
/// threads below — the caller's `sp` must have 16 bytes of headroom.
///
/// # Safety
/// `entry` must be a valid function pointer `fn(u64) -> !`-ish (its return is followed by
/// an exit), `sp` a valid stack with the argument slot free below it.
pub unsafe fn create_raw(entry: u64, sp: u64, arg: u64) -> Result<crate::handle::Handle> {
    // The child pops [sp] = entry, [sp+8] = arg — write them just below the given sp.
    let top = (sp & !15) - 16;
    let slot = top as *mut u64;
    slot.write(entry);
    slot.add(1).write(arg);
    let efd = sys::eventfd(0, 0o2000000)?; // EFD_CLOEXEC — the waitable thread object
    match clone_start(THREAD_FLAGS, top, core::ptr::null_mut()) {
        Ok(_tid) => {
            let handle = crate::handle::register(
                vibe_abi::obj::THREAD,
                Backing::Fd { fd: efd, aux: 0 },
            )?;
            Ok(handle)
        }
        Err(e) => {
            let _ = sys::fd_close(efd);
            Err(e)
        }
    }
}

/// clone(2) with a fresh child stack. Returns the child tid in the parent; in the child
/// control is transferred to the shim written at the stack top (this function never returns
/// there). Implemented in assembly because the child resumes with an empty stack: no Rust
/// locals may be live.
fn clone_start(flags: u64, sp: u64, ctid: *mut u32) -> Result<u64> {
    // SAFETY: the child path reads its entry point and argument from the new stack top,
    // written by the caller; the parent path is an ordinary syscall return.
    unsafe { clone_asm(flags, sp, ctid) }
}

#[cfg(target_arch = "x86_64")]
unsafe fn clone_asm(flags: u64, sp: u64, ctid: *mut u32) -> Result<u64> {
    let ret: i64;
    core::arch::asm!(
        // rdi = flags, rsi = child sp, rdx = ptid, r10 = ctid, r8 = tls (syscall nr 56)
        "mov rax, 56",
        "xor rdx, rdx",
        "mov r10, r9",
        "xor r8, r8",
        "syscall",
        "test rax, rax",
        "jnz 2f",
        // ---- child: rsp is the new stack; fn ptr then arg were written at its top ----
        "pop rax",      // entry shim
        "pop rdi",      // argument
        "xor rbp, rbp", // terminate frame chain
        "call rax",
        // shim never returns; if it does, exit the thread
        "mov rax, 60",
        "xor rdi, rdi",
        "syscall",
        "2:",
        // ---- parent ----
        in("rdi") flags,
        in("rsi") sp,
        in("r9") ctid as u64,
        lateout("rax") ret,
        lateout("r9") _,
        lateout("rdx") _,
        lateout("r10") _,
        lateout("r8") _,
        lateout("rcx") _,
        lateout("r11") _,
    );
    if ret > 0 {
        Ok(ret as u64)
    } else {
        Err(crate::error::Error::IO)
    }
}

struct Start<F, T> {
    f: F,
    packet: Arc<Packet<T>>,
    efd: u64,
    ctid: *mut u32,
}

extern "C" fn thread_shim<F, T>(arg: *mut Start<F, T>) -> !
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    // SAFETY: `arg` is the box leaked by `Builder::spawn` for this thread only.
    let start = unsafe { Box::from_raw(arg) };
    let Start { f, packet, efd, .. } = *start;
    let r = f();
    *packet.result.lock() = Some(r);
    drop(packet);
    // Signal completion, then exit this thread only (not the process).
    let one: u64 = 1;
    // SAFETY: `one` is 8 bytes on the stack, alive for the call.
    let buf = unsafe { core::slice::from_raw_parts(&one as *const u64 as *const u8, 8) };
    let _ = sys::fd_write(efd, buf);
    // The fd is NOT closed here: CLONE_FILES shares the fd table, so closing it
    // would destroy the eventfd underneath the joiner (the write is lost with
    // the object and the wait hangs forever). The JoinHandle owns the fd —
    // join/drop closes it.
    THREAD_COUNT.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
    sys::exit_thread()
}

/// Spawns a thread running `f`.
pub fn spawn<F, T>(f: F) -> Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    Builder::new().spawn(f)
}

/// Gives up the CPU.
pub fn yield_now() {
    sys::yield_now()
}
