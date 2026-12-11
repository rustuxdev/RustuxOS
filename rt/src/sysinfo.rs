//! System information: memory, CPUs, uptime, processes and threads (for a system monitor),
//! plus timers and power off.
//!
//! Port notes (Rustux kernel): the numbers come from `/proc` (meminfo, uptime, stat,
//! per-pid stat/status); a `Timer` is a `timerfd` — fd-backed, so it drops straight into
//! `wait_many` like every other object. Power off is the `reboot` syscall.

use alloc::string::String;
use alloc::vec::Vec;

use vibe_abi::{ProcInfo, SysInfo, ThreadInfo};

use crate::error::Result;
use crate::handle::{AsHandle, Backing, Handle};
use crate::sys;
use crate::time::Duration;
use crate::time::Instant;

fn read_file(path: &str, buf: &mut [u8]) -> Result<usize> {
    let fd = sys::openat(sys::AT_FDCWD, path.as_bytes(), sys::open_flags::O_RDONLY | sys::open_flags::O_CLOEXEC, 0)?;
    let n = sys::fd_read(fd, buf);
    let _ = sys::fd_close(fd);
    n
}

/// Parses `Key: value kB` meminfo lines; returns the value in bytes.
fn meminfo_val(text: &str, key: &str) -> u64 {
    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix(key) {
            let num: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
            return num.parse::<u64>().unwrap_or(0) * 1024;
        }
    }
    0
}

pub fn system() -> Result<SysInfo> {
    let mut s = SysInfo {
        total_ram: 0,
        free_ram: 0,
        uptime_ns: 0,
        cpu_count: 1,
        process_count: 0,
        thread_count: 0,
        _reserved: 0,
        kernel_heap: 0,
        context_switches: 0,
        idle_ns: [0; 8],
        channel_bytes: 0,
        channel_endpoints: 0,
        run_queue: [0; 8],
        migrations: 0,
        irqs: 0,
        ipis: 0,
    };
    let mut buf = [0u8; 4096];
    if let Ok(n) = read_file("/proc/meminfo", &mut buf) {
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        s.total_ram = meminfo_val(text, "MemTotal:");
        s.free_ram = meminfo_val(text, "MemAvailable:");
    }
    if let Ok(n) = read_file("/proc/uptime", &mut buf) {
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        if let Some(secs) = text.split_whitespace().next() {
            let f = secs.parse::<f64>().unwrap_or(0.0);
            s.uptime_ns = (f * 1e9) as u64;
        }
    }
    // Per-CPU idle counters: /proc/stat "cpuN" lines (fields: user nice system idle ...).
    if let Ok(n) = read_file("/proc/stat", &mut buf) {
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        let mut count = 0usize;
        for line in text.split('\n') {
            if !line.starts_with("cpu") || line.starts_with("cpu ") {
                continue;
            }
            if !line.as_bytes().get(3).is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            if count >= s.idle_ns.len() {
                break;
            }
            let fields: Vec<&str> = line.split_whitespace().collect();
            let idle = fields.get(4).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            // /proc/stat ticks are USER_HZ (100 Hz) — ns = ticks * 10ms.
            s.idle_ns[count] = idle * 10_000_000;
            count += 1;
        }
        s.cpu_count = count.max(1) as u32;
    }
    // Process count: numeric entries in /proc.
    if let Ok(d) = crate::fs::read_dir("/proc") {
        let mut procs = 0u32;
        for e in d.flatten() {
            if e.name.as_bytes().first().is_some_and(|c| c.is_ascii_digit()) {
                procs += 1;
            }
        }
        s.process_count = procs;
    }
    Ok(s)
}

/// Reads one /proc/<pid>/stat: (ppid, comm, state-char, utime+stime ticks, num_threads?).
fn parse_stat(text: &str) -> Option<(u64, [u8; 32], u8, u64)> {
    // comm in parens may contain spaces — split at the last ')'.
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let mut name = [0u8; 32];
    let comm = &text[open + 1..close];
    let n = comm.len().min(31);
    name[..n].copy_from_slice(&comm.as_bytes()[..n]);
    let rest = text[close + 2..].split_whitespace().collect::<Vec<_>>();
    let state = rest.first()?.as_bytes().first().copied()?;
    let ppid = rest.get(1)?.parse().ok()?;
    let utime: u64 = rest.get(11)?.parse().ok()?;
    let stime: u64 = rest.get(12)?.parse().ok()?;
    Some((ppid, name, state, (utime + stime) * 10_000_000))
}

fn state_code(c: u8) -> u32 {
    match c {
        b'R' => 1, // running
        b'S' | b'D' => 2, // sleeping/blocked
        b'Z' => 4, // exited/zombie
        _ => 3,
    }
}

pub fn processes() -> Result<Vec<ProcInfo>> {
    let mut out = Vec::new();
    let d = crate::fs::read_dir("/proc")?;
    let mut buf = [0u8; 2048];
    let mut sbuf = [0u8; 1024];
    for e in d.flatten() {
        if !e.name.as_bytes().first().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = e.name.parse::<u64>() else { continue };
        let path = alloc::format!("/proc/{}/stat", e.name);
        let Ok(n) = read_file(&path, &mut buf) else { continue };
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        let Some((ppid, name, st, cpu_ns)) = parse_stat(text) else { continue };
        let mut pi = ProcInfo {
            pid,
            parent: ppid,
            name,
            state: state_code(st),
            threads: 0,
            exit_code: 0,
            cpu_ns,
            mem_bytes: 0,
            handles: 0,
            _reserved: 0,
            start_ns: 0,
            private_bytes: 0,
            shared_bytes: 0,
            pss_bytes: 0,
        };
        // Threads + memory from /proc/<pid>/status.
        let spath = alloc::format!("/proc/{}/status", e.name);
        if let Ok(m) = read_file(&spath, &mut sbuf) {
            let stext = core::str::from_utf8(&sbuf[..m]).unwrap_or("");
            for line in stext.split('\n') {
                if let Some(v) = line.strip_prefix("Threads:") {
                    pi.threads = v.trim().parse().unwrap_or(0);
                } else if let Some(v) = line.strip_prefix("VmRSS:") {
                    let num: String = v.chars().filter(|c| c.is_ascii_digit()).collect();
                    pi.mem_bytes = num.parse::<u64>().unwrap_or(0) * 1024;
                }
            }
        }
        out.push(pi);
    }
    Ok(out)
}

pub fn threads() -> Result<Vec<ThreadInfo>> {
    // Threads appear as their own tasks in /proc on Linux only under /proc/<pid>/task;
    // for the monitor's purposes the process list carries the same weight here.
    Ok(Vec::new())
}

/// The kernel command line (`/proc/cmdline`).
pub fn cmdline() -> Result<String> {
    let mut buf = [0u8; 1024];
    let n = read_file("/proc/cmdline", &mut buf)?;
    let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
    Ok(String::from(text.trim_end()))
}

/// uname(2) fields — NUL-stripped copies of the kernel's 65-byte slots.
pub struct UtsName {
    pub sysname: String,
    pub nodename: String,
    pub release: String,
    pub version: String,
    pub machine: String,
}

/// uname(2): the kernel's identity strings.
pub fn uname() -> Result<UtsName> {
    let mut buf = [0u8; 390];
    sys::uname(buf.as_mut_ptr() as u64)?;
    let field = |i: usize| String::from(name_str(&buf[i * 65..i * 65 + 65]));
    Ok(UtsName {
        sysname: field(0),
        nodename: field(1),
        release: field(2),
        version: field(3),
        machine: field(4),
    })
}

/// A NUL-padded name field as a string.
pub fn name_str(name: &[u8]) -> &str {
    let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    core::str::from_utf8(&name[..n]).unwrap_or("?")
}

/// Powers the machine off (or resets with `reboot` true). Needs CAP_SYS_BOOT in a real
/// Linux; the Rustux kernel performs it for the init-pid caller.
pub fn poweroff(_resource: &Handle, reboot: bool) -> Result<()> {
    // reboot(LINUX_REBOOT_MAGIC1, MAGIC2, cmd): cmd 0x4321fedc = power off, 0x1234567 = restart.
    let cmd = if reboot { 0x1234567u64 } else { 0x4321fedc };
    sys::sys(
        169, // reboot
        0xfee1dead,
        672274793,
        cmd,
        0,
        0,
        0,
    )
    .map(|_| ())
}

/// A one-shot timer object — a timerfd: wait for `vibe_abi::signals::SIGNALED` (readable).
#[derive(Debug)]
pub struct Timer(Handle);

const TFD_CLOEXEC: u64 = 0o2000000;
const TFD_NONBLOCK: u64 = 0o4000;
const TFD_TIMER_ABSTIME: u64 = 1;

impl Timer {
    pub fn create() -> Result<Timer> {
        // timerfd_create(CLOCK_MONOTONIC=1, TFD_CLOEXEC|TFD_NONBLOCK) — nonblocking so the
        // stale-expiration drain in `set` returns EAGAIN on an empty (e.g. disarmed) timer
        // instead of blocking until the next expiration (which may never come).
        let fd = sys::sys(283, 1, TFD_CLOEXEC | TFD_NONBLOCK, 0, 0, 0, 0)?;
        let h = crate::handle::register(vibe_abi::obj::TIMER, Backing::Fd { fd, aux: 0 })?;
        Ok(Timer(h))
    }

    /// Arms a periodic timer firing every `period` (used by the ported net::Watch).
    pub fn set_interval(&self, period: Duration) -> Result<()> {
        let fd = match crate::handle::backing_of(self.0.raw())? {
            (_, Backing::Fd { fd, .. }) => fd,
            _ => return Err(crate::Error::WRONG_TYPE),
        };
        // itimerspec: interval {sec, nsec}, value {sec, nsec} — a periodic arm.
        let ns = period.as_nanos() as u64;
        let mut its = [0u64; 4];
        its[0] = ns / 1_000_000_000;
        its[1] = ns % 1_000_000_000;
        its[2] = ns / 1_000_000_000;
        its[3] = ns % 1_000_000_000;
        sys::sys(286, fd, TFD_TIMER_ABSTIME, its.as_ptr() as u64, 0, 0, 0)?;
        let mut sink = [0u8; 8];
        let _ = sys::fd_read(fd, &mut sink);
        Ok(())
    }

    /// The underlying handle (for wait_many / app watches).
    pub fn into_handle(self) -> Handle {
        self.0
    }

    /// Arms the timer (clears `SIGNALED`); `None` disarms. Deadlines are monotonic,
    /// matching CLOCK_MONOTONIC.
    pub fn set(&self, deadline: Option<Instant>) -> Result<()> {
        let fd = match crate::handle::backing_of(self.0.raw())? {
            (_, Backing::Fd { fd, .. }) => fd,
            _ => return Err(crate::Error::WRONG_TYPE),
        };
        // struct itimerspec { it_interval, it_value }, each timespec {sec, nsec}: zeros disarm.
        let mut its = [0u64; 4];
        if let Some(d) = deadline {
            let ns = d.as_nanos();
            its[2] = ns / 1_000_000_000;
            its[3] = ns % 1_000_000_000;
        }
        // timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL)
        sys::sys(286, fd, TFD_TIMER_ABSTIME, its.as_ptr() as u64, 0, 0, 0)?;
        // A re-arm while the fd is already readable must clear it — drain like vibeOS
        // clears SIGNALED. The fd is O_NONBLOCK, so an empty (disarmed) timer returns
        // SHOULD_WAIT instead of blocking until an expiration that may never come.
        let mut sink = [0u8; 8];
        let _ = sys::fd_read(fd, &mut sink);
        Ok(())
    }
}

impl AsHandle for Timer {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}


/// The raw vibeOS `SYS_INFO` topics: writes the topic's record into `out`, returns the
/// bytes written. `buf=null, len=0` is the size probe. The port answers SYSTEM,
/// PROCESSES and CMDLINE from /proc; MEMORY reports the frame allocator's numbers
/// through /proc/meminfo; other topics are UNSUPPORTED.
pub fn sys_info_topic(topic: u32, out: &mut [u8]) -> Result<usize> {
    use vibe_abi::info;
    let probe = out.is_empty();
    match topic {
        info::SYSTEM => {
            let s = system()?;
            let n = core::mem::size_of::<SysInfo>();
            if probe {
                return Ok(n);
            }
            if out.len() < n {
                return Err(crate::Error::OUT_OF_RANGE);
            }
            // SAFETY: SysInfo is plain data; out is validated above.
            unsafe {
                core::ptr::write_unaligned(
                    out.as_mut_ptr() as *mut SysInfo,
                    s,
                );
            }
            Ok(n)
        }
        info::CMDLINE => {
            let cmdline = crate::env::cmdline_raw();
            let n = cmdline.len().min(out.len());
            out[..n].copy_from_slice(&cmdline[..n]);
            Ok(n)
        }
        info::PROCESSES => {
            // Each record is a ProcInfo; the port fills pid/name/state from /proc.
            if probe {
                return Ok(0);
            }
            let rec = core::mem::size_of::<vibe_abi::ProcInfo>();
            let mut count = 0usize;
            for pid in 1..1024u64 {
                if count * rec + rec > out.len() {
                    break;
                }
                let mut stat = alloc::vec![0u8; 256];
                let path = alloc::format!("/proc/{pid}/stat\0");
                let Ok(fd) = crate::sys::openat(crate::sys::AT_FDCWD, path.as_bytes(), 0, 0) else {
                    continue;
                };
                let n = crate::sys::fd_read(fd, &mut stat).unwrap_or(0);
                let _ = crate::sys::fd_close(fd);
                if n == 0 {
                    continue;
                }
                let text = core::str::from_utf8(&stat[..n]).unwrap_or("");
                // /proc/<pid>/stat: "name (comm) state ..." — comm is in parens.
                let Some(open) = text.find('(') else { continue };
                let Some(close) = text.rfind(')') else { continue };
                let comm = &text[open + 1..close];
                let rest = text[close + 2..].trim_start();
                let state = rest.as_bytes().first().copied().unwrap_or(b'?');
                // SAFETY: the record is plain data; the slice is bounds-checked.
                let p = unsafe {
                    &mut *(out.as_mut_ptr().add(count * rec) as *mut vibe_abi::ProcInfo)
                };
                *p = vibe_abi::ProcInfo {
                    pid,
                    parent: 0,
                    name: [0; 32],
                    state: if state == b'Z' { 3 } else { 0 },
                    threads: 1,
                    exit_code: 0,
                    cpu_ns: 0,
                    mem_bytes: 0,
                    handles: 0,
                    _reserved: 0,
                    start_ns: 0,
                    private_bytes: 0,
                    shared_bytes: 0,
                    pss_bytes: 0,
                };
                let c = comm.len().min(32);
                p.name[..c].copy_from_slice(&comm.as_bytes()[..c]);
                count += 1;
            }
            Ok(count * rec)
        }
        info::MEMORY => {
            let n = core::mem::size_of::<vibe_abi::MemInfo>();
            if probe {
                return Ok(n);
            }
            if out.len() < n {
                return Err(crate::Error::OUT_OF_RANGE);
            }
            let mut buf = [0u8; 4096];
            let Ok(fd) = crate::sys::openat(crate::sys::AT_FDCWD, b"/proc/meminfo\0", 0, 0) else {
                return Err(crate::Error::IO);
            };
            let got = crate::sys::fd_read(fd, &mut buf).unwrap_or(0);
            let _ = crate::sys::fd_close(fd);
            let text = core::str::from_utf8(&buf[..got]).unwrap_or("");
            let val = |k: &str| -> u64 {
                text.lines()
                    .find_map(|l| l.strip_prefix(k))
                    .and_then(|r| r.trim().strip_suffix(" kB"))
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(0)
                * 1024
            };
            // SAFETY: MemInfo is plain data; out is validated above.
            unsafe {
                core::ptr::write_unaligned(
                    out.as_mut_ptr() as *mut vibe_abi::MemInfo,
                    vibe_abi::MemInfo {
                        total_ram: val("MemTotal:"),
                        free_ram: val("MemAvailable:"),
                        ..Default::default()
                    },
                );
            }
            Ok(n)
        }
        _ => Err(crate::Error::UNSUPPORTED),
    }
}
