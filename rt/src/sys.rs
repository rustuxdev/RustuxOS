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
pub fn debug_write(bytes: &[u8]) {
    let _ = sys(nr::WRITE, 2, ptr(bytes.as_ptr()), bytes.len() as u64, 0, 0, 0);
}

// ---- file descriptors ----

pub fn fd_read(fd: u64, buf: &mut [u8]) -> Result<usize> {
    sys(nr::READ, fd, ptr_mut(buf.as_mut_ptr()), buf.len() as u64, 0, 0, 0).map(|n| n as usize)
}

pub fn fd_write(fd: u64, buf: &[u8]) -> Result<usize> {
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
            errno::EAGAIN => Ok(()), // value already differed — fine, caller re-checks
            errno::EINTR => Ok(()),  // spurious wakeups are part of the futex contract
            e => Err(errno_to_error(e)),
        }
    }
}

pub fn futex_wake(addr: *const u32, count: u32) -> u32 {
    let r = raw_syscall(
        nr::FUTEX,
        addr as u64,
        FUTEX_WAKE | FUTEX_PRIVATE_FLAG,
        count as u64,
        0,
        0,
        0,
    );
    if r >= 0 { r as u32 } else { 0 }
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
        let n = sys(
            nr::GETRANDOM,
            ptr_mut(buf[done..].as_mut_ptr()),
            (buf.len() - done) as u64,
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

/// vibeOS `channel_write`: one message of bytes plus handles, non-blocking.
pub fn channel_write(raw: u32, data: &[u8], handles: &[u32]) -> Result<()> {
    // vibeOS copies the handles into the message — the sender keeps ownership — so
    // duplicate before the (moving) write. sh only ever passes bytes today.
    let mut hs = alloc::vec::Vec::new();
    for &h in handles {
        // SAFETY: the raw handle is the caller's live handle; the duplicate is a new
        // owned reference, consumed by write_raw.
        let owned = unsafe { crate::handle::Handle::from_raw(h) };
        let dup = owned.duplicate(vibe_abi::rights::SAME);
        let _ = owned.into_raw();
        hs.push(dup?);
    }
    crate::channel::Channel::write_raw(raw, data, &mut hs)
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

/// vibeOS `socket_send`: one send on a raw socket handle, non-blocking when `deadline`
/// is 0 (the tls stream flushes with 0 and polls for writability itself).
pub fn socket_send(raw: u32, data: &[u8], deadline: u64) -> Result<usize> {
    let fd = crate::handle::fd_of(raw)?;
    let n = sys(nr::SENDTO, fd, ptr(data.as_ptr()), data.len() as u64, 0, 0, 0)?;
    Ok(n as usize)
}

/// vibeOS `file_seek`: positional move on a file handle (whence like POSIX: 0/1/2).
pub fn file_seek(raw: u32, off: i64, whence: u32) -> Result<u64> {
    let fd = crate::handle::fd_of(raw)?;
    lseek(fd, off, whence as u64)
}
