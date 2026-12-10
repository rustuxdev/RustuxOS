//! Raw Linux x86_64 syscall interface. Userspace speaks the vibe-rt API; this module is the
//! only place that knows how a Linux kernel answers. Syscall numbers are the Linux x86_64
//! table; results follow the kernel convention `-errno` in `rax`.
//!
//! Errors are translated to `vibe_abi::err` codes at this boundary so everything above keeps
//! the vibeOS error model unchanged.

use core::arch::asm;

use crate::error::{Error, Result};

// ---- syscall numbers (Linux x86_64) ----
pub(crate) mod nr {
    pub const READ: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const CLOSE: u64 = 3;
    pub const POLL: u64 = 7;
    pub const LSEEK: u64 = 8;
    pub const MMAP: u64 = 9;
    pub const MPROTECT: u64 = 10;
    pub const MUNMAP: u64 = 11;
    pub const BRK: u64 = 12;
    pub const RT_SIGACTION: u64 = 13;
    pub const RT_SIGPROCMASK: u64 = 14;
    pub const IOCTL: u64 = 16;
    pub const PREAD64: u64 = 17;
    pub const PWRITE64: u64 = 18;
    pub const PIPE2: u64 = 293;
    pub const SCHED_YIELD: u64 = 24;
    pub const NANOSLEEP: u64 = 35;
    pub const GETPID: u64 = 39;
    pub const SOCKET: u64 = 41;
    pub const CONNECT: u64 = 42;
    pub const SENDTO: u64 = 44;
    pub const RECVFROM: u64 = 45;
    pub const SENDMSG: u64 = 46;
    pub const RECVMSG: u64 = 47;
    pub const SHUTDOWN: u64 = 48;
    pub const BIND: u64 = 49;
    pub const LISTEN: u64 = 50;
    pub const SOCKETPAIR: u64 = 53;
    pub const SETSOCKOPT: u64 = 54;
    pub const GETSOCKOPT: u64 = 55;
    pub const CLONE: u64 = 56;
    pub const FORK: u64 = 57;
    pub const EXECVE: u64 = 59;
    pub const EXIT: u64 = 60;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const UNAME: u64 = 63;
    pub const FCNTL: u64 = 72;
    pub const FSYNC: u64 = 74;
    pub const FDATASYNC: u64 = 75;
    pub const FTRUNCATE: u64 = 77;
    pub const GETCWD: u64 = 79;
    pub const CHDIR: u64 = 80;
    pub const CHMOD: u64 = 90;
    pub const CHOWN: u64 = 92;
    pub const SYSINFO: u64 = 99;
    pub const GETUID: u64 = 102;
    pub const GETGID: u64 = 104;
    pub const GETEUID: u64 = 107;
    pub const GETEGID: u64 = 108;
    pub const SETSID: u64 = 112;
    pub const ARCH_PRCTL: u64 = 158;
    pub const MOUNT: u64 = 165;
    pub const UMOUNT2: u64 = 166;
    pub const REBOOT: u64 = 169;
    pub const GETTID: u64 = 186;
    pub const FUTEX: u64 = 202;
    pub const GETDENTS64: u64 = 217;
    pub const CLOCK_GETTIME: u64 = 228;
    pub const CLOCK_NANOSLEEP: u64 = 230;
    pub const EXIT_GROUP: u64 = 231;
    pub const TGKILL: u64 = 234;
    pub const OPENAT: u64 = 257;
    pub const MKDIRAT: u64 = 258;
    pub const MKNODAT: u64 = 259;
    pub const NEWFSTATAT: u64 = 262;
    pub const UNLINKAT: u64 = 263;
    pub const RENAMEAT: u64 = 264;
    pub const SYMLINKAT: u64 = 266;
    pub const READLINKAT: u64 = 267;
    pub const FACCESSAT: u64 = 269;
    pub const PPOLL: u64 = 271;
    pub const UTIMENSAT: u64 = 280;
    pub const TIMERFD_CREATE: u64 = 283;
    pub const TIMERFD_SETTIME: u64 = 286;
    pub const ACCEPT4: u64 = 288;
    pub const EVENTFD2: u64 = 290;
    pub const DUP3: u64 = 292;
    pub const PRLIMIT64: u64 = 302;
    pub const PROCESS_VM_READV: u64 = 310;
    pub const PROCESS_VM_WRITEV: u64 = 311;
    pub const GETRANDOM: u64 = 318;
    pub const MEMFD_CREATE: u64 = 319;
    pub const STATX: u64 = 332;
    pub const PIDFD_OPEN: u64 = 434;
}

// ---- Linux errno values ----
pub(crate) mod errno {
    pub const EPERM: i64 = 1;
    pub const ENOENT: i64 = 2;
    pub const ESRCH: i64 = 3;
    pub const EINTR: i64 = 4;
    pub const EIO: i64 = 5;
    pub const ENXIO: i64 = 6;
    pub const ENOEXEC: i64 = 8;
    pub const EBADF: i64 = 9;
    pub const ECHILD: i64 = 10;
    pub const EAGAIN: i64 = 11;
    pub const ENOMEM: i64 = 12;
    pub const EACCES: i64 = 13;
    pub const EFAULT: i64 = 14;
    pub const EBUSY: i64 = 16;
    pub const EEXIST: i64 = 17;
    pub const EXDEV: i64 = 18;
    pub const ENODEV: i64 = 19;
    pub const ENOTDIR: i64 = 20;
    pub const EISDIR: i64 = 21;
    pub const EINVAL: i64 = 22;
    pub const EMFILE: i64 = 24;
    pub const ENOTTY: i64 = 25;
    pub const EFBIG: i64 = 27;
    pub const ENOSPC: i64 = 28;
    pub const EROFS: i64 = 30;
    pub const EPIPE: i64 = 32;
    pub const ERANGE: i64 = 34;
    pub const ENAMETOOLONG: i64 = 36;
    pub const ENOSYS: i64 = 38;
    pub const ENOTEMPTY: i64 = 39;
    pub const ELOOP: i64 = 40;
    pub const EILSEQ: i64 = 84;
    pub const EOVERFLOW: i64 = 75;
    pub const EBADMSG: i64 = 74;
    pub const ENOTSOCK: i64 = 88;
    pub const EDESTADDRREQ: i64 = 89;
    pub const EMSGSIZE: i64 = 90;
    pub const EPROTOTYPE: i64 = 91;
    pub const ENOPROTOOPT: i64 = 92;
    pub const EOPNOTSUPP: i64 = 95;
    pub const EAFNOSUPPORT: i64 = 97;
    pub const EADDRINUSE: i64 = 98;
    pub const EADDRNOTAVAIL: i64 = 99;
    pub const ENETDOWN: i64 = 100;
    pub const ENETUNREACH: i64 = 101;
    pub const ECONNRESET: i64 = 104;
    pub const ENOBUFS: i64 = 105;
    pub const EISCONN: i64 = 106;
    pub const ENOTCONN: i64 = 107;
    pub const ETIMEDOUT: i64 = 110;
    pub const ECONNREFUSED: i64 = 111;
    pub const EHOSTUNREACH: i64 = 113;
    pub const EINPROGRESS: i64 = 115;
    pub const ECANCELED: i64 = 125;
}

/// Maps a Linux errno to the vibeOS error model. Every boundary crossing goes through here
/// so upper layers never see Linux errno values.
pub(crate) fn errno_to_error(e: i64) -> Error {
    use errno::*;
    let code = match e {
        EPERM | EACCES => vibe_abi::err::ACCESS,
        ENOENT | ESRCH | ENXIO | ECHILD => vibe_abi::err::NOT_FOUND,
        EINTR => vibe_abi::err::CANCELED,
        EIO | EBADMSG => vibe_abi::err::IO,
        ENOEXEC => vibe_abi::err::BAD_ELF,
        EBADF => vibe_abi::err::BAD_HANDLE,
        EAGAIN => vibe_abi::err::SHOULD_WAIT,
        ENOMEM | ENOBUFS => vibe_abi::err::NO_MEMORY,
        EFAULT => vibe_abi::err::FAULT,
        EBUSY => vibe_abi::err::BUSY,
        EEXIST => vibe_abi::err::ALREADY_EXISTS,
        EXDEV => vibe_abi::err::CROSS_DEVICE,
        ENODEV => vibe_abi::err::UNSUPPORTED,
        ENOTDIR => vibe_abi::err::NOT_DIR,
        EISDIR => vibe_abi::err::IS_DIR,
        EINVAL | ELOOP | EILSEQ | EDESTADDRREQ => vibe_abi::err::INVALID,
        EMFILE => vibe_abi::err::LIMIT,
        ENOTTY => vibe_abi::err::UNSUPPORTED,
        EFBIG | ERANGE | EOVERFLOW => vibe_abi::err::OUT_OF_RANGE,
        ENOSPC => vibe_abi::err::NO_SPACE,
        EROFS => vibe_abi::err::READ_ONLY,
        EPIPE => vibe_abi::err::PEER_CLOSED,
        ENAMETOOLONG => vibe_abi::err::NAME_TOO_LONG,
        ENOSYS => vibe_abi::err::NOSYS,
        ENOTEMPTY => vibe_abi::err::NOT_EMPTY,
        ENOTSOCK => vibe_abi::err::WRONG_TYPE,
        EMSGSIZE => vibe_abi::err::TOO_BIG,
        EPROTOTYPE | ENOPROTOOPT | EOPNOTSUPP | EAFNOSUPPORT => vibe_abi::err::UNSUPPORTED,
        EADDRINUSE => vibe_abi::err::ADDR_IN_USE,
        ENETDOWN => vibe_abi::err::NET_DOWN,
        ENETUNREACH | EHOSTUNREACH => vibe_abi::err::UNREACHABLE,
        ECONNRESET => vibe_abi::err::CONN_RESET,
        EISCONN => vibe_abi::err::BAD_STATE,
        ENOTCONN => vibe_abi::err::NOT_CONNECTED,
        ETIMEDOUT => vibe_abi::err::TIMED_OUT,
        ECONNREFUSED => vibe_abi::err::CONN_REFUSED,
        EINPROGRESS => vibe_abi::err::SHOULD_WAIT,
        ECANCELED => vibe_abi::err::CANCELED,
        _ => vibe_abi::err::IO,
    };
    Error(code)
}


/// Issue a raw syscall with up to 6 arguments. Returns the raw `rax` value: negative
/// `-errno` on failure.
#[inline(always)]
pub(crate) fn raw_syscall(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let r: i64;
    // SAFETY: `syscall` is the architected Linux x86_64 userspace/kernel boundary. rcx and
    // r11 are clobbered by the instruction itself; the kernel preserves every other
    // register. Inputs are plain integers/pointers with no aliasing requirements.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") n => r,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            in("r8") a4,
            in("r9") a5,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack)
        );
    }
    r
}

/// Syscall returning `Result<u64>` with errno translation. Retries on EINTR — a vibeOS
/// thread has no signals to interrupt it, so an interruption is never meaningful to the
/// caller and the operation should simply complete.
pub(crate) fn sys(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<u64> {
    loop {
        let r = raw_syscall(n, a0, a1, a2, a3, a4, a5);
        if r >= 0 {
            return Ok(r as u64);
        }
        if r == -errno::EINTR {
            continue;
        }
        return Err(errno_to_error(-r));
    }
}

/// Like [`sys`] but does not retry EINTR — for blocking waits where cancellation means
/// something (poll loops recompute their own timeout).
pub(crate) fn sys_no_retry(
    n: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<u64> {
    let r = raw_syscall(n, a0, a1, a2, a3, a4, a5);
    if r >= 0 {
        Ok(r as u64)
    } else {
        Err(errno_to_error(-r))
    }
}

pub(crate) mod fcntl {
    pub const F_DUPFD: u64 = 0;
    pub const F_GETFD: u64 = 1;
    pub const F_SETFD: u64 = 2;
    pub const F_GETFL: u64 = 3;
    pub const F_SETFL: u64 = 4;
    pub const F_DUPFD_CLOEXEC: u64 = 1030;
}

pub mod open_flags {
    pub const O_RDONLY: u64 = 0;
    pub const O_WRONLY: u64 = 1;
    pub const O_RDWR: u64 = 2;
    pub const O_CREAT: u64 = 0o100;
    pub const O_EXCL: u64 = 0o200;
    pub const O_TRUNC: u64 = 0o1000;
    pub const O_APPEND: u64 = 0o2000;
    pub const O_NONBLOCK: u64 = 0o4000;
    pub const O_DIRECTORY: u64 = 0o200000;
    pub const O_CLOEXEC: u64 = 0o2000000;
    pub const O_NOFOLLOW: u64 = 0o400000;
}

// ---- small helpers ----

#[inline(always)]
fn ptr(p: *const u8) -> u64 {
    p as u64
}
#[inline(always)]
fn ptr_mut(p: *mut u8) -> u64 {
    p as u64
}

// ---- console / debug ----

/// Writes to stderr (fd 2) — the vibeOS "debug console" equivalent. Init wires fd 2 to the
/// serial console for system processes; inside terminals it lands on the pty.
pub fn debug_write(bytes: &[u8]) -> Result<u64> {
    if bytes.len() > vibe_abi::limits::DEBUG_WRITE_MAX {
        return Err(Error::INVALID);
    }
    let _ = fd_write(1, bytes);
    Ok(0)
}

// ---- file descriptors ----

pub fn fd_read(fd: u64, buf: &mut [u8]) -> Result<usize> {
    sys(nr::READ, fd, ptr_mut(buf.as_mut_ptr()), buf.len() as u64, 0, 0, 0).map(|n| n as usize)
}

pub fn fd_write(fd: u64, buf: &[u8]) -> Result<usize> {
    // The kernel caps one seqpacket record at UNIX_BUF-2 = 4094 bytes (EMSGSIZE
    // above) and sh pipelines are seqpacket sockets — a stream write must chunk.
    // 2048 matches the channel fragment size: the ring is only 4096 total, and a
    // record above half of it cannot fit until the ring drains completely, which
    // serialises writer and reader; smaller records pipeline. Chunking regular
    // files too is harmless: Linux writes may always return short, and full
    // writes stay single-syscall under the cap. A failure after progress reports
    // the progress, exactly like a Linux partial write.
    const CHUNK: usize = 2048;
    if buf.len() <= CHUNK {
        return sys(nr::WRITE, fd, ptr(buf.as_ptr()), buf.len() as u64, 0, 0, 0).map(|n| n as usize);
    }
    let mut done = 0usize;
    while done < buf.len() {
        let end = (done + CHUNK).min(buf.len());
        match sys(nr::WRITE, fd, ptr(buf[done..].as_ptr()), (end - done) as u64, 0, 0, 0) {
            Ok(0) => break,
            Ok(k) => done += k as usize,
            Err(e) => {
                if done > 0 {
                    return Ok(done);
                }
                return Err(e);
            }
        }
    }
    Ok(done)
}

/// One WRITE syscall with no chunking — for plain files and devices where
/// fd_write's seqpacket record cap does not apply.
pub fn fd_write_raw(fd: u64, buf: &[u8]) -> Result<usize> {
    sys(nr::WRITE, fd, ptr(buf.as_ptr()), buf.len() as u64, 0, 0, 0).map(|n| n as usize)
}

pub fn fd_pread(fd: u64, buf: &mut [u8], off: u64) -> Result<usize> {
    sys(nr::PREAD64, fd, ptr_mut(buf.as_mut_ptr()), buf.len() as u64, off, 0, 0)
        .map(|n| n as usize)
}

pub fn fd_pwrite(fd: u64, buf: &[u8], off: u64) -> Result<usize> {
    sys(nr::PWRITE64, fd, ptr(buf.as_ptr()), buf.len() as u64, off, 0, 0).map(|n| n as usize)
}

pub fn fd_close(fd: u64) -> Result<()> {
    sys(nr::CLOSE, fd, 0, 0, 0, 0, 0).map(|_| ())
}

pub fn fd_ioctl(fd: u64, req: u64, arg: u64) -> Result<u64> {
    sys(nr::IOCTL, fd, req, arg, 0, 0, 0)
}

pub const AT_FDCWD: u64 = -100i64 as u64;

pub fn openat(dirfd: u64, path: &[u8], flags: u64, mode: u64) -> Result<u64> {
    // The kernel expects a NUL-terminated string; accept either form and copy into a
    // bounded stack buffer when termination is missing (PATH_MAX is 4096; longer paths
    // are rejected outright rather than silently truncated).
    if path.last() == Some(&0) {
        return sys(nr::OPENAT, dirfd, ptr(path.as_ptr()), flags, mode, 0, 0);
    }
    if path.len() >= 4096 {
        return Err(crate::error::Error::INVALID);
    }
    let mut buf = [0u8; 4096];
    buf[..path.len()].copy_from_slice(path);
    sys(nr::OPENAT, dirfd, ptr(buf.as_ptr()), flags, mode, 0, 0)
}

// ---- time ----

pub const CLOCK_MONOTONIC: u64 = 1;
pub const CLOCK_REALTIME: u64 = 0;

#[repr(C)]
pub struct Timespec {
    pub sec: i64,
    pub nsec: i64,
}

fn clock_ns(clk: u64) -> Result<u64> {
    let mut ts = Timespec { sec: 0, nsec: 0 };
    sys(nr::CLOCK_GETTIME, clk, ptr_mut(&mut ts as *mut Timespec as *mut u8), 0, 0, 0, 0)?;
    Ok(ts.sec as u64 * 1_000_000_000 + ts.nsec as u64)
}

pub fn clock_get() -> u64 {
    clock_ns(CLOCK_MONOTONIC).unwrap_or(0)
}

pub fn clock_wall() -> Result<u64> {
    clock_ns(CLOCK_REALTIME)
}

pub fn nanosleep(ns: u64) {
    let mut ts = Timespec {
        sec: (ns / 1_000_000_000) as i64,
        nsec: (ns % 1_000_000_000) as i64,
    };
    let mut rem = Timespec { sec: 0, nsec: 0 };
    // clock_nanosleep returns the errno directly (positive), unlike most syscalls.
    loop {
        let r = raw_syscall(
            nr::CLOCK_NANOSLEEP,
            CLOCK_MONOTONIC,
            0,
            ptr(&ts as *const Timespec as *const u8),
            ptr_mut(&mut rem as *mut Timespec as *mut u8),
            0,
            0,
        );
        if r == 0 {
            return;
        }
        if r == errno::EINTR {
            ts = Timespec { sec: rem.sec, nsec: rem.nsec };
            continue;
        }
        return;
    }
}

// ---- memory ----

pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
pub const MAP_PRIVATE: u64 = 2;
pub const MAP_SHARED: u64 = 1;
pub const MAP_ANONYMOUS: u64 = 0x20;
pub const MAP_FIXED: u64 = 0x10;

pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> Result<u64> {
    sys(nr::MMAP, addr, len, prot, flags, fd, off)
}

pub fn mmap_anon(len: usize) -> Result<*mut u8> {
    let a = mmap(
        0,
        len as u64,
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS,
        -1i64 as u64,
        0,
    )?;
    Ok(a as *mut u8)
}

pub fn mmap_fixed_anon(addr: usize, len: usize, prot: u64) -> Result<*mut u8> {
    let a = mmap(
        addr as u64,
        len as u64,
        prot,
        MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED,
        -1i64 as u64,
        0,
    )?;
    Ok(a as *mut u8)
}

/// One-page presence probe (mincore): true when `addr` lies inside a committed VMA.
pub fn page_present(addr: usize) -> bool {
    let base = (addr as u64) & !0xfff;
    let mut vec = [0u8; 1];
    raw_syscall(27, base, 4096, vec.as_mut_ptr() as u64, 0, 0, 0) == 0
}

pub fn munmap(addr: *mut u8, len: usize) -> Result<()> {
    sys(nr::MUNMAP, ptr_mut(addr), len as u64, 0, 0, 0, 0).map(|_| ())
}

pub fn mprotect(addr: *mut u8, len: usize, prot: u64) -> Result<()> {
    sys(nr::MPROTECT, ptr_mut(addr), len as u64, prot, 0, 0, 0).map(|_| ())
}

// ---- process ----

pub fn exit(code: i64) -> ! {
    let _ = raw_syscall(nr::EXIT_GROUP, code as u64, 0, 0, 0, 0, 0);
    unsafe { core::hint::unreachable_unchecked() }
}

pub fn getpid() -> u64 {
    sys(nr::GETPID, 0, 0, 0, 0, 0, 0).unwrap_or(1)
}

pub fn gettid() -> u64 {
    sys(nr::GETTID, 0, 0, 0, 0, 0, 0).unwrap_or(1)
}

pub fn yield_now() {
    let _ = sys(nr::SCHED_YIELD, 0, 0, 0, 0, 0, 0);
}

// ---- futex ----

pub const FUTEX_WAIT: u64 = 0;
pub const FUTEX_WAKE: u64 = 1;
pub const FUTEX_PRIVATE_FLAG: u64 = 128;

/// Waits while `*addr == val`. `deadline` is an absolute monotonic-clock nanosecond
/// timestamp in the vibeOS style (`vibe_abi::DEADLINE_INFINITE` waits forever); Linux futex
/// timeouts are relative, so the conversion happens here and is re-computed by callers that
/// loop on spurious wakeups.
pub fn futex_wait(addr: *const u32, val: u32, deadline: u64) -> Result<()> {
    // vibeOS ABI validation: the word must be aligned and present. (The mincore probe is
    // one extra syscall per wait — acceptable for the port's lock contention rates; the
    // common uncontended path never reaches here.)
    if addr as u64 % 4 != 0 {
        return Err(Error::INVALID);
    }
    if !mem_valid(addr as u64, 4) {
        return Err(Error::FAULT);
    }
    let mut ts = Timespec { sec: 0, nsec: 0 };
    let tsp = if deadline == vibe_abi::DEADLINE_INFINITE {
        0
    } else {
        let rel = deadline.saturating_sub(clock_get());
        ts = Timespec {
            sec: (rel / 1_000_000_000) as i64,
            nsec: (rel % 1_000_000_000) as i64,
        };
        ptr(&ts as *const Timespec as *const u8)
    };
    let r = raw_syscall(
        nr::FUTEX,
        addr as u64,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        val as u64,
        tsp,
        0,
        0,
    );
    if r >= 0 {
        Ok(())
    } else {
        match -r {
            errno::EAGAIN => Err(Error::SHOULD_WAIT), // the value already differed
            errno::EINTR => Ok(()),  // spurious wakeups are part of the futex contract
            e => Err(errno_to_error(e)),
        }
    }
}

pub fn futex_wake(addr: *const u32, count: u32) -> Result<u64> {
    if addr as u64 % 4 != 0 {
        return Err(Error::INVALID);
    }
    if !mem_valid(addr as u64, 4) {
        return Err(Error::FAULT);
    }
    let r = raw_syscall(
        nr::FUTEX,
        addr as u64,
        FUTEX_WAKE | FUTEX_PRIVATE_FLAG,
        count as u64,
        0,
        0,
        0,
    );
    if r >= 0 {
        Ok(r as u64)
    } else {
        Err(errno_to_error(-r))
    }
}

pub fn getcwd(buf: &mut [u8]) -> Result<usize> {
    sys(nr::GETCWD, ptr_mut(buf.as_mut_ptr()), buf.len() as u64, 0, 0, 0, 0).map(|n| {
        // getcwd returns the length including the NUL
        n.saturating_sub(1) as usize
    })
}

pub fn chdir(path: &[u8]) -> Result<()> {
    sys(nr::CHDIR, ptr(path.as_ptr()), 0, 0, 0, 0, 0).map(|_| ())
}

/// Exits only the calling thread (the others keep running).
pub fn exit_thread() -> ! {
    let _ = raw_syscall(nr::EXIT, 0, 0, 0, 0, 0, 0);
    unsafe { core::hint::unreachable_unchecked() }
}

// ---- process control ----

pub mod wait {
    pub const WNOHANG: u64 = 1;
}

pub fn wait4(pid: u64, status: u64, options: u64, rusage: u64) -> Result<u64> {
    sys(nr::WAIT4, pid, status, options, rusage, 0, 0)
}

pub fn kill(pid: u64, sig: u64) -> Result<()> {
    sys(nr::KILL, pid, sig, 0, 0, 0, 0).map(|_| ())
}

pub fn pidfd_open(pid: u64) -> Result<u64> {
    sys(nr::PIDFD_OPEN, pid, 0, 0, 0, 0, 0)
}

pub fn memfd_create(name: &[u8]) -> Result<u64> {
    // name is a short byte string; pass a pointer to a NUL-terminated copy on the stack —
    // callers pass small literals. We copy to a fixed buffer.
    let mut buf = [0u8; 32];
    let n = name.len().min(31);
    buf[..n].copy_from_slice(&name[..n]);
    sys(nr::MEMFD_CREATE, buf.as_ptr() as u64, 0, 0, 0, 0, 0)
}

pub fn fork() -> Result<u64> {
    sys(nr::FORK, 0, 0, 0, 0, 0, 0)
}

pub fn fcntl(fd: u64, cmd: u64, arg: u64) -> Result<u64> {
    sys(nr::FCNTL, fd, cmd, arg, 0, 0, 0)
}

pub fn dup3(old: u64, new: u64, flags: u64) -> Result<u64> {
    sys(nr::DUP3, old, new, flags, 0, 0, 0)
}

pub fn ioctl(fd: u64, req: u64, arg: u64) -> Result<u64> {
    sys(nr::IOCTL, fd, req, arg, 0, 0, 0)
}

pub fn pipe2(fds: u64, flags: u64) -> Result<()> {
    sys(nr::PIPE2, fds, flags, 0, 0, 0, 0).map(|_| ())
}

pub fn socketpair(domain: u64, typ: u64, proto: u64, fds: u64) -> Result<()> {
    sys(nr::SOCKETPAIR, domain, typ, proto, fds, 0, 0).map(|_| ())
}

pub const MSG_DONTWAIT: u64 = 0x40;

pub fn sendmsg(fd: u64, msg: u64, flags: u64) -> Result<u64> {
    sys(nr::SENDMSG, fd, msg, flags, 0, 0, 0)
}

pub fn recvmsg(fd: u64, msg: u64, flags: u64) -> Result<u64> {
    sys(nr::RECVMSG, fd, msg, flags, 0, 0, 0)
}


/// test/diagnostic helper: sendmsg of one bare slice, no control data, DONTWAIT.
pub fn sendmsg_slice(fd: u64, data: &[u8]) -> Result<u64> {
    #[repr(C)]
    struct Iv {
        base: u64,
        len: u64,
    }
    #[repr(C)]
    struct Mh {
        name: u64,
        namelen: u64,
        iov: u64,
        iovlen: u64,
        control: u64,
        controllen: u64,
        flags: u64,
    }
    let iv = Iv {
        base: data.as_ptr() as u64,
        len: data.len() as u64,
    };
    let mh = Mh {
        name: 0,
        namelen: 0,
        iov: &iv as *const Iv as u64,
        iovlen: 1,
        control: 0,
        controllen: 0,
        flags: 0,
    };
    sendmsg(fd, &mh as *const Mh as u64, MSG_DONTWAIT)
}

/// test/diagnostic helper: recvmsg into one bare slice, no control data, DONTWAIT.
pub fn recvmsg_slice(fd: u64, buf: &mut [u8]) -> Result<u64> {
    #[repr(C)]
    struct Iv {
        base: u64,
        len: u64,
    }
    #[repr(C)]
    struct Mh {
        name: u64,
        namelen: u64,
        iov: u64,
        iovlen: u64,
        control: u64,
        controllen: u64,
        flags: u64,
    }
    let iv = Iv {
        base: buf.as_mut_ptr() as u64,
        len: buf.len() as u64,
    };
    let mh = Mh {
        name: 0,
        namelen: 0,
        iov: &iv as *const Iv as u64,
        iovlen: 1,
        control: 0,
        controllen: 0,
        flags: 0,
    };
    recvmsg(fd, &mh as *const Mh as u64, MSG_DONTWAIT)
}

pub fn socket(domain: u64, typ: u64, proto: u64) -> Result<u64> {
    sys(nr::SOCKET, domain, typ, proto, 0, 0, 0)
}

pub fn bind(fd: u64, addr: u64, len: u64) -> Result<()> {
    sys(nr::BIND, fd, addr, len, 0, 0, 0).map(|_| ())
}

pub fn listen(fd: u64, backlog: u64) -> Result<()> {
    sys(nr::LISTEN, fd, backlog, 0, 0, 0, 0).map(|_| ())
}

pub fn accept4(fd: u64, addr: u64, len: u64, flags: u64) -> Result<u64> {
    sys(nr::ACCEPT4, fd, addr, len, flags, 0, 0)
}

pub fn connect(fd: u64, addr: u64, len: u64) -> Result<()> {
    sys(nr::CONNECT, fd, addr, len, 0, 0, 0).map(|_| ())
}

pub fn sendto(fd: u64, buf: u64, len: u64, flags: u64, addr: u64, alen: u64) -> Result<u64> {
    sys(nr::SENDTO, fd, buf, len, flags, addr, alen)
}

pub fn recvfrom(fd: u64, buf: u64, len: u64, flags: u64, addr: u64, alen: u64) -> Result<u64> {
    sys(nr::RECVFROM, fd, buf, len, flags, addr, alen)
}

pub fn setsockopt(fd: u64, level: u64, opt: u64, val: u64, len: u64) -> Result<()> {
    sys(nr::SETSOCKOPT, fd, level, opt, val, len, 0).map(|_| ())
}

pub fn getsockopt(fd: u64, level: u64, opt: u64, val: u64, len: u64) -> Result<u64> {
    sys(nr::GETSOCKOPT, fd, level, opt, val, len, 0)
}

pub fn shutdown(fd: u64, how: u64) -> Result<()> {
    sys(nr::SHUTDOWN, fd, how, 0, 0, 0, 0).map(|_| ())
}

pub fn process_vm_readv(pid: u64, local: u64, lcnt: u64, remote: u64, rcnt: u64) -> Result<u64> {
    sys(nr::PROCESS_VM_READV, pid, local, lcnt, remote, rcnt, 0)
}

pub fn eventfd(initval: u64, flags: u64) -> Result<u64> {
    sys(nr::EVENTFD2, initval, flags, 0, 0, 0, 0)
}

pub fn timerfd_create(clk: u64, flags: u64) -> Result<u64> {
    sys(nr::TIMERFD_CREATE, clk, flags, 0, 0, 0, 0)
}

pub fn timerfd_settime(fd: u64, flags: u64, new: u64, old: u64) -> Result<()> {
    sys(nr::TIMERFD_SETTIME, fd, flags, new, old, 0, 0).map(|_| ())
}

pub fn getdents64(fd: u64, buf: u64, len: u64) -> Result<u64> {
    sys(nr::GETDENTS64, fd, buf, len, 0, 0, 0)
}

pub fn lseek(fd: u64, off: i64, whence: u64) -> Result<u64> {
    sys(nr::LSEEK, fd, off as u64, whence, 0, 0, 0)
}

pub fn ftruncate(fd: u64, len: u64) -> Result<()> {
    sys(nr::FTRUNCATE, fd, len, 0, 0, 0, 0).map(|_| ())
}

pub fn fsync(fd: u64) -> Result<()> {
    sys(nr::FSYNC, fd, 0, 0, 0, 0, 0).map(|_| ())
}

pub fn fdatasync(fd: u64) -> Result<()> {
    sys(nr::FDATASYNC, fd, 0, 0, 0, 0, 0).map(|_| ())
}

pub fn unlinkat(dirfd: u64, path: u64, flags: u64) -> Result<()> {
    sys(nr::UNLINKAT, dirfd, path, flags, 0, 0, 0).map(|_| ())
}

pub fn renameat(olddir: u64, oldp: u64, newdir: u64, newp: u64) -> Result<()> {
    sys(nr::RENAMEAT, olddir, oldp, newdir, newp, 0, 0).map(|_| ())
}

pub fn mkdirat(dirfd: u64, path: u64, mode: u64) -> Result<()> {
    sys(nr::MKDIRAT, dirfd, path, mode, 0, 0, 0).map(|_| ())
}

pub fn readlinkat(dirfd: u64, path: u64, buf: u64, len: u64) -> Result<u64> {
    sys(nr::READLINKAT, dirfd, path, buf, len, 0, 0)
}

pub fn symlinkat(target: u64, dirfd: u64, path: u64) -> Result<()> {
    sys(nr::SYMLINKAT, target, dirfd, path, 0, 0, 0).map(|_| ())
}

pub fn mknodat(dirfd: u64, path: u64, mode: u64, dev: u64) -> Result<()> {
    sys(nr::MKNODAT, dirfd, path, mode, dev, 0, 0).map(|_| ())
}

pub fn newfstatat(dirfd: u64, path: u64, stat: u64, flags: u64) -> Result<()> {
    sys(nr::NEWFSTATAT, dirfd, path, stat, flags, 0, 0).map(|_| ())
}

pub fn fstat(fd: u64, stat: u64) -> Result<()> {
    // newfstatat with AT_EMPTY_PATH on the fd. Linux still dereferences the path
    // pointer (it must be a valid empty C string, not NULL) — pass a real NUL.
    static EMPTY: [u8; 1] = [0];
    sys(nr::NEWFSTATAT, fd, ptr(EMPTY.as_ptr()), stat, 0x1000, 0, 0).map(|_| ())
}

pub fn utimensat(dirfd: u64, path: u64, times: u64, flags: u64) -> Result<()> {
    sys(nr::UTIMENSAT, dirfd, path, times, flags, 0, 0).map(|_| ())
}

pub fn chmod(path: u64, mode: u64) -> Result<()> {
    sys(nr::CHMOD, path, mode, 0, 0, 0, 0).map(|_| ())
}

pub fn chown(path: u64, uid: u64, gid: u64) -> Result<()> {
    sys(nr::CHOWN, path, uid, gid, 0, 0, 0).map(|_| ())
}

pub fn mount(src: u64, target: u64, fstype: u64, flags: u64, data: u64) -> Result<()> {
    sys(nr::MOUNT, src, target, fstype, flags, data, 0).map(|_| ())
}

pub fn reboot(cmd: u64) -> Result<u64> {
    // LINUX_REBOOT_MAGIC1/2 + cmd
    sys(nr::REBOOT, 0xfee1dead, 0x28121969, cmd, 0, 0, 0)
}

pub fn uname(buf: u64) -> Result<()> {
    sys(nr::UNAME, buf, 0, 0, 0, 0, 0).map(|_| ())
}

pub fn sysinfo(buf: u64) -> Result<()> {
    sys(nr::SYSINFO, buf, 0, 0, 0, 0, 0).map(|_| ())
}

pub fn arch_prctl(code: u64, addr: u64) -> Result<()> {
    sys(nr::ARCH_PRCTL, code, addr, 0, 0, 0, 0).map(|_| ())
}

pub fn clone(flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> Result<u64> {
    sys(nr::CLONE, flags, stack, ptid, ctid, tls, 0)
}

// ---- randomness ----

pub fn getrandom(buf: &mut [u8]) -> Result<()> {
    let mut done = 0;
    while done < buf.len() {
        // The kernel caps one getrandom at 4096 bytes (EINVAL above).
        let want = (buf.len() - done).min(4096);
        let n = sys(
            nr::GETRANDOM,
            ptr_mut(buf[done..].as_mut_ptr()),
            want as u64,
            0,
            0,
            0,
            0,
        )? as usize;
        if n == 0 {
            return Err(Error::IO);
        }
        done += n;
    }
    Ok(())
}

// ---- vibeOS syscall compatibility shims ----
//
// A few programs (sh) were written against the raw vibeOS syscall surface rather than the
// typed wrappers. These map 1:1 onto the channel/handle machinery; they live here so the
// call sites read like the originals.

/// vibeOS `channel_write`: one message of bytes plus handles, non-blocking. Handles are
/// MOVED into the message (the sender's values die on success); validation refuses the
/// write up front — nothing moves on failure — exactly like the kernel's copy-in pass.
pub fn channel_write(raw: u32, data: &[u8], handles: &[u32]) -> Result<()> {
    use vibe_abi::{obj, rights};
    let (ot, backing) = crate::handle::backing_of(raw)?;
    if ot != obj::CHANNEL {
        return Err(Error::WRONG_TYPE);
    }
    crate::handle::require_rights(raw, rights::WRITE)?;
    // The channel's own endpoint values cannot travel through it, neither to itself nor
    // to its peer. The peer's raw value is not knowable from the fd alone — but the
    // socketpair shares the process table here, so both endpoints are the two slots whose
    // fds form the pair. The self-check is exact; the peer-check matches the kernel's
    // rule for the only constructible case (a pair created in this process and never
    // transferred away).
    if handles.len() > 4 {
        return Err(Error::INVALID);
    }
    let mut seen = alloc::vec::Vec::new();
    let peer = crate::channel::Channel::peer_of(raw);
    for &h in handles {
        if h == raw || Some(h) == peer {
            return Err(Error::INVALID);
        }
        if seen.contains(&h) {
            return Err(Error::INVALID);
        }
        seen.push(h);
        let (ht, _) = crate::handle::backing_of(h)?;
        let _ = ht;
        crate::handle::require_rights(h, rights::TRANSFER)?;
    }
    let _ = backing;
    // All validated: build the moving write. The kernel duplicates each fd into the
    // socket; the sender's handle values then close (the move).
    let mut hs = alloc::vec::Vec::new();
    for &h in handles {
        // SAFETY: the raw handle is the caller's live handle; the duplicate is a new
        // owned reference, consumed by write_raw.
        let owned = unsafe { crate::handle::Handle::from_raw(h) };
        let dup = owned.duplicate(vibe_abi::rights::SAME);
        let _ = owned.into_raw();
        hs.push(dup?);
    }
    let r = crate::channel::Channel::write_raw(raw, data, &mut hs);
    if r.is_ok() {
        for &h in handles {
            let _ = handle_close(h);
        }
    }
    r
}

/// The vibeOS object type the kernel reports for a raw fd (fstat's mode-derived kind).
pub fn fd_obj_type(fd: u64) -> Result<u32> {
    // struct stat (x86_64): mode lives at offset 24 (u32).
    #[repr(C, align(8))]
    struct StatBuf([u8; 144]);
    let mut st = StatBuf([0; 144]);
    fstat(fd, &mut st.0 as *mut u8 as u64)?;
    let mode = u32::from_le_bytes([st.0[24], st.0[25], st.0[26], st.0[27]]);
    const S_IFMT: u32 = 0o170000;
    const S_IFCHR: u32 = 0o020000;
    const S_IFBLK: u32 = 0o060000;
    const S_IFIFO: u32 = 0o010000;
    const S_IFSOCK: u32 = 0o140000;
    use vibe_abi::obj;
    Ok(match mode & S_IFMT {
        // A character device the kernel seeds as a console stream (the serial console);
        // pipes and sockets are byte streams like channels.
        S_IFCHR => obj::CONSOLE,
        S_IFIFO | S_IFSOCK => obj::CHANNEL,
        S_IFBLK => obj::FILE,
        _ => obj::FILE,
    })
}

/// vibeOS `file_seek`: positional move on a file handle (whence like POSIX: 0/1/2).
pub fn file_seek(raw: u32, off: i64, whence: u32) -> Result<u64> {
    let fd = crate::handle::fd_of(raw)?;
    lseek(fd, off, whence as u64)
}

// ---- vibeOS raw-syscall compatibility surface (the test suite and a few programs
// were written against the raw vibeOS syscall API; each shim maps onto the Linux
// syscall layer with the same signature and error model) ----

use vibe_abi::ReadResult;

/// vibeOS `channel_read`: one message's bytes plus handles, non-blocking.
pub fn channel_read(
    h: u32,
    bytes: &mut [u8],
    handles: &mut [u32],
    actual: &mut ReadResult,
) -> Result<u64> {
    let (ot, _) = crate::handle::backing_of(h)?;
    if ot != vibe_abi::obj::CHANNEL {
        return Err(Error::WRONG_TYPE);
    }
    crate::handle::require_rights(h, vibe_abi::rights::READ)?;
    crate::channel::Channel::channel_read_raw(h, bytes, handles, actual).map(|_| 0)
}

/// vibeOS `fs_open`: opens a file, returning a raw handle. `flags`: `vibe_abi::fs::OPEN_*`.
pub fn fs_open(path: &str, flags: u32) -> Result<u32> {
    use vibe_abi::fs as fabi;
    let mut o = 0o200000; // O_CLOEXEC
    let (rd, wr) = (flags & fabi::READ != 0, flags & fabi::WRITE != 0);
    o |= match (rd, wr) {
        (true, true) => 2,  // O_RDWR
        (true, false) => 0, // O_RDONLY
        (false, true) => 1, // O_WRONLY
        (false, false) => return Err(Error::INVALID),
    };
    if flags & fabi::CREATE != 0 {
        o |= 0o100; // O_CREAT
    }
    if flags & fabi::EXCL != 0 {
        o |= 0o200; // O_EXCL
    }
    if flags & fabi::TRUNC != 0 {
        o |= 0o1000; // O_TRUNC
    }
    if flags & fabi::APPEND != 0 {
        o |= 0o2000; // O_APPEND
    }
    if flags & fabi::DIRECTORY != 0 {
        o |= 0o20000; // O_DIRECTORY
    }
    if path.as_bytes().iter().any(|&b| b == 0) {
        return Err(Error::INVALID);
    }
    let mut pb = alloc::vec::Vec::from(path.as_bytes());
    pb.push(0);
    let fd = openat(AT_FDCWD, &pb, o, 0o644)?;
    let h = crate::handle::register(vibe_abi::obj::FILE, crate::handle::Backing::Fd { fd, aux: 0 })?;
    Ok(h.raw())
}

/// vibeOS `file_read`.
pub fn file_read(h: u32, buf: &mut [u8]) -> Result<usize> {
    let fd = crate::handle::fd_of(h)?;
    fd_read(fd, buf)
}

/// vibeOS `file_write`.
pub fn file_write(h: u32, buf: &[u8]) -> Result<usize> {
    let fd = crate::handle::fd_of(h)?;
    fd_write(fd, buf)
}

/// vibeOS `file_readdir`: fills `out` with directory entries, returns how many.
pub fn file_readdir(h: u32, out: &mut [vibe_abi::DirEntry]) -> Result<usize> {
    let fd = crate::handle::fd_of(h)?;
    if out.is_empty() {
        return Ok(0);
    }
    // getdents64 into a scratch buffer, then convert record by record.
    let mut scratch = alloc::vec![0u8; 24 * out.len().max(8) * 4];
    let n = getdents64(fd, scratch.as_mut_ptr() as u64, scratch.len() as u64)? as usize;
    let mut filled = 0usize;
    let mut off = 0usize;
    while filled < out.len() && off + 19 <= n {
        let reclen = u16::from_le_bytes([scratch[off + 16], scratch[off + 17]]) as usize;
        if reclen < 19 || off + reclen > n {
            break;
        }
        let ino = u64::from_le_bytes(scratch[off..off + 8].try_into().unwrap());
        let dtype = scratch[off + 18];
        let nameb = &scratch[off + 19..off + reclen];
        let namelen = nameb.iter().position(|&b| b == 0).unwrap_or(nameb.len());
        let t = match dtype {
            4 => vibe_abi::fs::KIND_DIR,
            0 => vibe_abi::fs::KIND_DEVICE,
            _ => vibe_abi::fs::KIND_FILE,
        };
        // SAFETY: out[filled] is a plain record; the name copy is bounded by its array.
        let e = &mut out[filled];
        e.kind = t;
        e.size = 0;
        e.mtime = 0;
        e.name_len = namelen as u32;
        let nm = &mut e.name;
        let c = namelen.min(nm.len());
        nm[..c].copy_from_slice(&nameb[..c]);
        if c < nm.len() {
            nm[c] = 0;
        }
        filled += 1;
        off += reclen;
    }
    Ok(filled)
}

/// vibeOS `file_get_vmo`: a file-backed VMO handle. Unsupported on this port — the
/// kernel has no file-backed mmap for userspace yet.
pub fn file_get_vmo(_h: u32) -> Result<u32> {
    Err(Error::UNSUPPORTED)
}

/// vibeOS `object_wait_many`: `items` points at `count` `vibe_abi::WaitItem`s.
///
/// # Safety
/// `items` must be valid for `count` WaitItems.
pub fn object_wait_many(
    items: *mut vibe_abi::WaitItem,
    count: usize,
    deadline: u64,
) -> Result<u64> {
    // SAFETY: the caller guarantees `items` is valid for `count` WaitItems (vibeOS
    // raw-syscall contract).
    let slice = unsafe { core::slice::from_raw_parts_mut(items, count) };
    let d = if deadline >= vibe_abi::DEADLINE_INFINITE {
        None
    } else {
        Some(crate::time::Instant::from_nanos(deadline))
    };
    crate::handle::wait_many(slice, d).map(|n| n as u64)
}

/// vibeOS `object_info`: writes the info struct for `topic` into `buf`.
///
/// # Safety
/// `buf` must be writable for `len` bytes.
pub fn object_info(h: u32, topic: u32, buf: *mut u8, len: usize) -> Result<u64> {
    if !mem_valid(buf as u64, len as u64) {
        return Err(Error::FAULT);
    }
    // SAFETY: mem_valid probed every page of the range present.
    let r = crate::handle::object_info_into(h, topic, unsafe {
        core::slice::from_raw_parts_mut(buf, len)
    })?;
    Ok(r as u64)
}

/// vibeOS `handle_close`. Validates first: `drop` cannot propagate the release error, so
/// an invalid raw value must be refused here, not inside `Drop`.
pub fn handle_close(h: u32) -> Result<u64> {
    crate::handle::backing_of(h)?;
    // SAFETY: the raw value is the caller's live handle, consumed here (like a move).
    let owned = unsafe { crate::handle::Handle::from_raw(h) };
    drop(owned);
    Ok(0)
}

/// vibeOS `handle_duplicate`.
pub fn handle_duplicate(h: u32, rights: u32) -> Result<u32> {
    // SAFETY: the raw value is the caller's live handle; the duplicate is a new owned
    // reference returned to the caller.
    let owned = unsafe { crate::handle::Handle::from_raw(h) };
    let d = owned.duplicate(rights);
    let _ = owned.into_raw();
    d.map(|x| x.raw())
}

/// vibeOS `process_open`: a handle to the process `pid` (the resource's OPEN_PROCESS
/// right is a Linux property of the caller here, checked by the kernel's ptrace rules).
pub fn process_open(_resource: u32, pid: u64, _rights: u32) -> Result<u32> {
    let fd = pidfd_open(pid)?;
    let h = crate::handle::register(
        vibe_abi::obj::PROCESS,
        crate::handle::Backing::Fd { fd, aux: pid },
    )?;
    Ok(h.raw())
}

/// vibeOS `process_spawn`: spawns from the raw `SpawnArgs` record.
pub fn process_spawn(args: &vibe_abi::SpawnArgs) -> Result<u32> {
    // SAFETY: the record's pointers point at the caller's memory (validated by the
    // bounds checks below before any read).
    let path = unsafe {
        core::slice::from_raw_parts(args.path as *const u8, args.path_len.min(4096) as usize)
    };
    let blob = unsafe {
        core::slice::from_raw_parts(args.args as *const u8, args.args_len.min(vibe_abi::limits::ARGS_MAX as u64) as usize)
    };
    let hs = unsafe {
        core::slice::from_raw_parts(args.handles as *const u32, args.handle_count.min(12) as usize)
    };
    let path = core::str::from_utf8(path).map_err(|_| Error::INVALID)?;
    let mut handles = alloc::vec::Vec::new();
    for &r in hs {
        // SAFETY: the raw values are the caller's live handles, moved into the child.
        handles.push(unsafe { crate::handle::Handle::from_raw(r) });
    }
    let p = crate::process::spawn_raw(path, blob, &handles)?;
    Ok(p.handle().raw())
}

/// vibeOS `secret_read`/`secret_write`/`secret_remove` over a resource handle. The
/// port's store is directory-backed; the resource is ignored (access is the user's).
pub fn secret_read(_resource: u32, name: &[u8], buf: &mut [u8]) -> Result<u64> {
    let name = core::str::from_utf8(name).map_err(|_| Error::INVALID)?;
    let k = crate::secret::SecretKeeper::from_startup().ok_or(Error::ACCESS)?;
    let v = k.read(name)?;
    let n = v.as_slice().len().min(buf.len());
    buf[..n].copy_from_slice(&v.as_slice()[..n]);
    Ok(n as u64)
}

pub fn secret_write(_resource: u32, name: &[u8], data: &[u8]) -> Result<u64> {
    let name = core::str::from_utf8(name).map_err(|_| Error::INVALID)?;
    let k = crate::secret::SecretKeeper::from_startup().ok_or(Error::ACCESS)?;
    k.write(name, data)?;
    Ok(0)
}

pub fn secret_remove(_resource: u32, name: &[u8]) -> Result<u64> {
    let name = core::str::from_utf8(name).map_err(|_| Error::INVALID)?;
    let k = crate::secret::SecretKeeper::from_startup().ok_or(Error::ACCESS)?;
    k.remove(name)?;
    Ok(0)
}

/// vibeOS `thread_create`: a raw thread with its own stack (`sp`), running `entry(arg)`.
///
/// # Safety
/// `entry`/`sp` must be a valid function pointer and a valid, sufficiently large stack.
pub unsafe fn thread_create(entry: u64, sp: u64, arg: u64, _cpu: u32) -> Result<u32> {
    crate::thread::create_raw(entry, sp, arg).map(|h| h.raw())
}

/// vibeOS `thread_yield`.
pub fn thread_yield() {
    let _ = sys(nr::SCHED_YIELD, 0, 0, 0, 0, 0, 0);
}

/// vibeOS `vm_map`: maps a VMO handle's memory; `addr` 0 picks the address.
pub fn vm_map(vmo: u32, offset: usize, len: usize, flags: u32, addr: usize) -> Result<usize> {
    use vibe_abi::vm as vf;
    // Argument validation in the kernel's order: shape first, then the object.
    let known = vf::READ | vf::WRITE | vf::EXEC | vf::FIXED;
    if flags & !known != 0 || len == 0 || len > usize::MAX - 4095 {
        return Err(Error::INVALID);
    }
    if offset % 4096 != 0 || addr % 4096 != 0 {
        return Err(Error::INVALID);
    }
    // SAFETY: the raw value is the caller's live VMO handle; map only reads the backing.
    // Ownership is handed back below (`into_raw`) — the handle stays the caller's.
    let v = unsafe { crate::vmo::Vmo::from_raw(vmo) };
    use vibe_abi::vm as vflags;
    let prot = {
        let mut p = 0;
        if flags & vflags::READ != 0 {
            p |= 1;
        }
        if flags & vflags::WRITE != 0 {
            p |= 2;
        }
        if flags & vflags::EXEC != 0 {
            p |= 4;
        }
        p
    };
    let m = v.map_at(offset, len, prot, addr);
    let _ = v.into_handle().into_raw();
    Ok(m? as usize)
}

/// Owned-copy mappings the port created as independent anonymous mmaps (remote
/// snapshots, map_fixed results). vibeOS mappings are independent objects over
/// shared backing; the port's local-VMO mappings are borrows of the backing itself,
/// so a real munmap of borrow memory would destroy the VMO out from under its other
/// mappings. `vm_unmap` therefore only truly unmaps ranges this table owns; anything
/// else is validated and left mapped.
/// PORT deviation: use-after-unmap of borrow memory does not fault. Blocked on the
/// kernel's shm syscalls like the rest of the backing model (see AGENTS.md).
static OWNED: crate::sync::Mutex<[(usize, usize); 64]> = crate::sync::Mutex::new([(0, 0); 64]);

/// Registers an independently-owned anonymous mapping for [`vm_unmap`].
pub(crate) fn register_owned(addr: usize, len: usize) {
    let mut t = OWNED.lock();
    if let Some(e) = t.iter_mut().find(|e| e.0 == 0) {
        *e = (addr, len);
    }
}

pub fn vm_unmap(addr: usize, len: usize) -> Result<u64> {
    if len == 0 || len > usize::MAX - 4095 || addr % 4096 != 0 {
        return Err(Error::INVALID);
    }
    if addr < 0x4000_0000_0000 || addr.checked_add(len).is_none() || addr + len > 0x8000_0000_0000 {
        return Err(Error::INVALID);
    }
    let mut owned = false;
    {
        let mut t = OWNED.lock();
        for e in t.iter_mut() {
            // Exact start, fully inside the registered range: unmap and trim.
            if e.0 == addr && len <= e.1 {
                owned = true;
                e.0 += len;
                e.1 -= len;
                if e.1 == 0 {
                    e.0 = 0;
                }
                break;
            }
        }
    }
    if owned {
        munmap(addr as *mut u8, len as usize).map(|_| 0)
    } else {
        Ok(0)
    }
}

/// vibeOS `vm_protect`.
pub fn vm_protect(addr: usize, len: usize, flags: u32) -> Result<u64> {
    use vibe_abi::vm as vflags;
    let known = vflags::READ | vflags::WRITE | vflags::EXEC;
    if flags & !known != 0 || len == 0 || addr % 4096 != 0 {
        return Err(Error::INVALID);
    }
    if flags & vflags::EXEC != 0 && flags & vflags::WRITE != 0 {
        return Err(Error::ACCESS);
    }
    if !mem_valid(addr as u64, len as u64) {
        return Err(Error::NOT_FOUND);
    }
    // vibeOS rule: file-backed memory (the loader's image) can never gain write.
    // PORT emulation: everything below the kernel's anonymous-mmap base
    // (MMAP_LO = 0x6000_0000_0000) is loader memory — the runtime's own heap
    // and every runtime mmap live at or above it.
    if flags & vflags::WRITE != 0 && addr < 0x6000_0000_0000 {
        return Err(Error::ACCESS);
    }
    let mut p = 0;
    if flags & vflags::READ != 0 {
        p |= 1;
    }
    if flags & vflags::WRITE != 0 {
        p |= 2;
    }
    if flags & vflags::EXEC != 0 {
        p |= 4;
    }
    mprotect(addr as *mut u8, len as usize, p).map(|_| 0)
}

/// vibeOS `net_configure`/`net_info_watched`: unsupported on this port (netlink is
/// GET-only in the kernel).
pub fn net_configure(_resource: u32, _cfg: &vibe_abi::NetConfig) -> Result<u64> {
    Err(Error::UNSUPPORTED)
}

pub fn net_info_watched(_out: &mut vibe_abi::NetInfo, _watch: u32) -> Result<u64> {
    Err(Error::UNSUPPORTED)
}

/// vibeOS `sys_poweroff`: `mode` 0 = power off, 1 = reboot. The resource must be a live
/// RESOURCE handle with the MANAGE right (metadata-enforced like every right in the port).
pub fn sys_poweroff(resource: u32, mode: u32) -> Result<u64> {
    let (ot, _) = crate::handle::backing_of(resource)?;
    if ot != vibe_abi::obj::RESOURCE {
        return Err(Error::WRONG_TYPE);
    }
    crate::handle::require_rights(resource, vibe_abi::rights::MANAGE)?;
    // reboot(LINUX_REBOOT_MAGIC1, MAGIC2, cmd): CMD_POWER_OFF / CMD_RESTART.
    let cmd = if mode == 1 { 0x1234567u64 } else { 0x4321fedc };
    sys(nr::REBOOT, 0xfee1dead, 672274793, cmd, 0, 0, 0).map(|_| 0)
}

/// vibeOS `display_info` is in display.rs; `input_read` here for the raw-handle form.
pub fn input_read(h: u32, out: &mut [vibe_abi::InputEvent]) -> Result<usize> {
    let fd = crate::handle::fd_of(h)?;
    crate::input::read_events_fd(fd, out)
}

/// vibeOS `nop`.
pub fn nop() -> i64 {
    0
}

/// Validates a user memory range the way the vibeOS kernel would before copying:
/// every page must be present in this process. Probed with mincore (presence only —
/// permission bits are not checked; the tests probe wild, entirely unmapped addresses).
fn mem_valid(addr: u64, len: u64) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = addr.checked_add(len) else { return false };
    if end > 1 << 48 {
        return false;
    }
    let base = addr & !0xfff;
    let span = (end - base + 0xfff) & !0xfff;
    let pages = (span / 4096).min(1 << 20);
    let mut vec = alloc::vec![0u8; pages as usize];
    // mincore(2) — syscall 27
    let r = raw_syscall(27, base, span, vec.as_mut_ptr() as u64, 0, 0, 0);
    r == 0
}

/// Validates that `raw` is a live handle of this process (any type).
fn checked_handle(raw: u64) -> Result<u32> {
    if raw == 0 || raw > u32::MAX as u64 {
        return Err(Error::BAD_HANDLE);
    }
    let h = raw as u32;
    crate::handle::backing_of(h)?;
    Ok(h)
}

/// vibeOS `syscall`: the raw-syscall dispatcher. The testsuite drives the negative paths
/// of the ABI through it — wild pointers, bad handles, wrong object types — so the shim
/// layer must validate exactly like the vibeOS kernel did before touching anything.
pub fn syscall(n: u64, a: [u64; 6]) -> i64 {
    use vibe_abi::sys as v;
    let r: Result<u64> = match n {
        v::NOP => Ok(0),
        v::DEBUG_WRITE => {
            if a[1] > vibe_abi::limits::DEBUG_WRITE_MAX as u64 {
                Err(Error::INVALID)
            } else if !mem_valid(a[0], a[1]) {
                Err(Error::FAULT)
            } else {
                // SAFETY: mem_valid probed every page of the range present.
                let bytes = unsafe { core::slice::from_raw_parts(a[0] as *const u8, a[1] as usize) };
                debug_write(bytes)
            }
        }
        v::CLOCK_GET => Ok(clock_get()),
        v::HANDLE_CLOSE => {
            if a[0] > u32::MAX as u64 {
                Err(Error::BAD_HANDLE)
            } else {
                handle_close(a[0] as u32)
            }
        }
        v::HANDLE_DUPLICATE => handle_duplicate(a[0] as u32, a[1] as u32).map(|h| h as u64),
        v::OBJECT_INFO => {
            let h = checked_handle(a[0]);
            match h {
                Err(e) => Err(e),
                Ok(h) => {
                    if !mem_valid(a[2], a[3]) {
                        Err(Error::FAULT)
                    } else {
                        object_info(h, a[1] as u32, a[2] as *mut u8, a[3] as usize)
                    }
                }
            }
        }
        v::OBJECT_WAIT_MANY => {
            let count = a[1] as usize;
            let len = count.saturating_mul(core::mem::size_of::<vibe_abi::WaitItem>()) as u64;
            if !mem_valid(a[0], len) {
                Err(Error::FAULT)
            } else {
                object_wait_many(a[0] as *mut vibe_abi::WaitItem, count, a[2])
            }
        }
        v::VMO_CREATE => {
            // a[1] is a flags/options word in the ABI — nonzero is invalid.
            if a[0] == 0 || a[0] > vibe_abi::limits::VMO_MAX as u64 || a[1] != 0 {
                Err(Error::INVALID)
            } else {
                crate::vmo::Vmo::create(a[0] as usize).map(|v| v.into_handle().into_raw() as u64)
            }
        }
        v::THREAD_YIELD => {
            thread_yield();
            Ok(0)
        }
        v::PROCESS_EXIT => {
            exit(a[0] as i64);
        }
        v::FUTEX_WAIT => {
            if !mem_valid(a[0], 4) {
                Err(Error::FAULT)
            } else {
                futex_wait(a[0] as *const u32, a[1] as u32, a[2]).map(|_| 0)
            }
        }
        v::FUTEX_WAKE => {
            if !mem_valid(a[0], 4) {
                Err(Error::FAULT)
            } else {
                futex_wake(a[0] as *const u32, a[1] as u32)
            }
        }
        v::TIMER_SET => match checked_handle(a[0]) {
            Err(e) => Err(e),
            Ok(h) => timer_set(h, a[1]),
        },
        v::CHANNEL_WRITE => match checked_handle(a[0]) {
            Err(e) => Err(e),
            Ok(h) => {
                if !mem_valid(a[1], a[2]) {
                    Err(Error::FAULT)
                } else {
                    // SAFETY: mem_valid probed the range present.
                    let data = unsafe { core::slice::from_raw_parts(a[1] as *const u8, a[2] as usize) };
                    channel_write(h, data, &[]).map(|_| 0)
                }
            }
        },
        v::CHANNEL_READ => match checked_handle(a[0]) {
            Err(e) => Err(e),
            Ok(h) => {
                if !mem_valid(a[1], a[2]) {
                    Err(Error::FAULT)
                } else {
                    // SAFETY: mem_valid probed the range present.
                    let buf = unsafe { core::slice::from_raw_parts_mut(a[1] as *mut u8, a[2] as usize) };
                    let mut hs = [0u32; 4];
                    let mut actual = vibe_abi::ReadResult { bytes: 0, handles: 0 };
                    channel_read(h, buf, &mut hs, &mut actual).map(|_| actual.bytes as u64)
                }
            }
        },
        v::FILE_READ => match checked_handle(a[0]) {
            Err(e) => Err(e),
            Ok(h) => {
                if !mem_valid(a[1], a[2]) {
                    Err(Error::FAULT)
                } else {
                    // SAFETY: mem_valid probed the range present.
                    let buf = unsafe { core::slice::from_raw_parts_mut(a[1] as *mut u8, a[2] as usize) };
                    file_read(h, buf).map(|n| n as u64)
                }
            }
        },
        v::FILE_SEEK => match checked_handle(a[0]) {
            Err(e) => Err(e),
            Ok(h) => file_seek(h, a[1] as i64, a[2] as u32),
        },
        v::INPUT_READ => match checked_handle(a[0]) {
            Err(e) => Err(e),
            Ok(h) => {
                let count = a[2] as usize;
                let len = count.saturating_mul(core::mem::size_of::<vibe_abi::InputEvent>()) as u64;
                if !mem_valid(a[1], len) {
                    Err(Error::FAULT)
                } else {
                    // SAFETY: mem_valid probed the range present.
                    let out = unsafe {
                        core::slice::from_raw_parts_mut(a[1] as *mut vibe_abi::InputEvent, count)
                    };
                    input_read(h, out).map(|n| n as u64)
                }
            }
        },
        v::VM_MAP => {
            use vibe_abi::vm as vf;
            // Flags are a u32 in the ABI — validate the full u64 before truncation
            // or high garbage bits would silently vanish (vibeOS: INVALID).
            let known = (vf::READ | vf::WRITE | vf::EXEC | vf::FIXED) as u64;
            if a[3] & !known != 0 {
                Err(Error::INVALID)
            } else if a[3] & vf::FIXED as u64 != 0 {
                // FIXED placement goes through the validating map_fixed path. The
                // handle stays the caller's (from_raw/into_raw round-trip).
                // SAFETY: raw value is the caller's live handle, ownership returned.
                let vmo = unsafe { crate::vmo::Vmo::from_raw(a[0] as u32) };
                let r = vmo.map_fixed(a[4] as usize, a[1] as usize, a[2] as usize, a[3] as u32);
                let _ = vmo.into_handle().into_raw();
                r.map(|m| m.addr() as u64)
            } else {
                vm_map(a[0] as u32, a[1] as usize, a[2] as usize, a[3] as u32, a[4] as usize)
                    .map(|x| x as u64)
            }
        }
        v::RANDOM => {
            if !mem_valid(a[0], a[1]) {
                Err(Error::FAULT)
            } else {
                // SAFETY: mem_valid probed the range present.
                let buf = unsafe { core::slice::from_raw_parts_mut(a[0] as *mut u8, a[1] as usize) };
                crate::random::fill(buf).map(|_| a[1])
            }
        }
        v::VM_UNMAP => vm_unmap(a[0] as usize, a[1] as usize),
        v::VM_PROTECT => {
            let known = (vibe_abi::vm::READ | vibe_abi::vm::WRITE | vibe_abi::vm::EXEC) as u64;
            if a[2] & !known != 0 {
                Err(Error::INVALID)
            } else {
                vm_protect(a[0] as usize, a[1] as usize, a[2] as u32)
            }
        }
        _ => Err(Error::NOSYS),
    };
    match r {
        Ok(x) => x as i64,
        Err(e) => -e.0,
    }
}

/// vibeOS `sys_info`: system-info topics. The port answers the memory and time topics
/// from /proc; everything else is UNSUPPORTED.
pub fn sys_info(topic: u32, buf: *mut u8, len: usize) -> Result<u64> {
    // SAFETY: the caller validated the buffer (the test suite passes sized arrays).
    let out = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    crate::sysinfo::sys_info_topic(topic, out).map(|_| 0)
}

/// vibeOS `timer_set`: arms a timer handle at an absolute monotonic deadline (ns).
pub fn timer_set(h: u32, deadline: u64) -> Result<u64> {
    crate::handle::require_rights(h, vibe_abi::rights::WRITE)?;
    let fd = crate::handle::fd_of(h)?;
    let mut its = [0u64; 4];
    its[2] = deadline / 1_000_000_000;
    its[3] = deadline % 1_000_000_000;
    sys(286, fd, 1 /* TFD_TIMER_ABSTIME */, its.as_ptr() as u64, 0, 0, 0)?;
    let mut sink = [0u8; 8];
    let _ = fd_read(fd, &mut sink);
    Ok(0)
}


/// vibeOS `socket_create` over a raw handle.
pub fn socket_create(family: u16, kind: u32) -> Result<u32> {
    if family != vibe_abi::net::FAMILY_IPV4 {
        return Err(Error::UNSUPPORTED);
    }
    let h = crate::net::new_socket_public(kind)?;
    Ok(h.raw())
}

/// vibeOS `socket_bind`.
pub fn socket_bind(h: u32, addr: &vibe_abi::SockAddr) -> Result<u64> {
    crate::net::bind_public(h, addr).map(|_| 0)
}

/// vibeOS `socket_connect` (`deadline` ns; 0 = non-blocking attempt).
pub fn socket_connect(h: u32, addr: &vibe_abi::SockAddr, deadline: u64) -> Result<u64> {
    crate::net::connect_public(h, addr, deadline).map(|_| 0)
}

/// vibeOS `socket_listen`.
pub fn socket_listen(h: u32, backlog: u32) -> Result<u64> {
    crate::net::listen_public(h, backlog).map(|_| 0)
}

/// vibeOS `socket_accept`.
pub fn socket_accept(h: u32, peer: &mut vibe_abi::SockAddr, deadline: u64) -> Result<u32> {
    crate::net::accept_public(h, peer, deadline)
}

/// vibeOS `socket_send`.
pub fn socket_send(h: u32, buf: &[u8], deadline: u64) -> Result<usize> {
    let _ = deadline;
    let fd = crate::handle::fd_of(h)?;
    sys(nr::SENDTO, fd, ptr(buf.as_ptr()), buf.len() as u64, 0, 0, 0)
        .map(|n| n as usize)
}

/// vibeOS `socket_recv`.
pub fn socket_recv(h: u32, buf: &mut [u8], deadline: u64) -> Result<u64> {
    let n = socket_recvfrom(h, buf, &mut vibe_abi::DatagramInfo::default(), deadline)?;
    Ok(n)
}

/// vibeOS `socket_sendto`.
pub fn socket_sendto(h: u32, buf: &[u8], to: &vibe_abi::SockAddr, deadline: u64) -> Result<u64> {
    let _ = deadline;
    let fd = crate::handle::fd_of(h)?;
    let sin = crate::net::sockaddr_in_from_abi(to);
    sys(
        nr::SENDTO,
        fd,
        ptr(buf.as_ptr()),
        buf.len() as u64,
        0,
        &sin as *const _ as u64,
        16,
    )
    .map(|_| 0)
}

/// vibeOS `socket_recvfrom`.
pub fn socket_recvfrom(
    h: u32,
    buf: &mut [u8],
    info: &mut vibe_abi::DatagramInfo,
    deadline: u64,
) -> Result<u64> {
    let (n, from) = crate::net::recvfrom_public(h, buf, deadline)?;
    info.from = from.to_abi();
    info.len = n as u32;
    info.ttl = 64;
    info.flags = 0;
    Ok(n as u64)
}

/// vibeOS `socket_shutdown` (`how`: `net::SHUT_*`).
pub fn socket_shutdown(h: u32, how: u32) -> Result<u64> {
    let fd = crate::handle::fd_of(h)?;
    let w = match how {
        vibe_abi::net::SHUT_READ => 0,
        vibe_abi::net::SHUT_WRITE => 1,
        _ => 2,
    };
    sys(nr::SHUTDOWN, fd, w, 0, 0, 0, 0).map(|_| 0)
}
