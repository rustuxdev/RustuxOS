//! Networking, std-like: addresses, [`TcpStream`], [`TcpListener`], [`UdpSocket`],
//! name resolution ([`resolve`], [`ToSocketAddrs`]) and the interface state
//! ([`interface`]). Ported onto the Rustux kernel's Linux-ABI socket layer
//! (AF_INET over the kernel's TCP/UDP stack, AF_NETLINK for interface state).
//!
//! Sockets are handles: they close on drop (a TCP connection then finishes in the
//! background) and can be waited on with [`crate::handle::wait_many`] together with
//! anything else (`READABLE`, `WRITABLE`, `PEER_CLOSED`). Blocking calls honour the
//! timeouts set on the socket and an optional overall deadline
//! ([`TcpStream::set_deadline`]) — the fds are nonblocking and every bounded wait is a
//! `ppoll` with the remaining time.
//!
//! Divergences from vibeOS (documented, kernel-side gaps):
//! * [`PingSocket`] (ICMP echo) is unsupported — the kernel has no AF_INET raw/ICMP
//!   sockets yet; `ping` tools report it gracefully.
//! * [`configure`]/[`set_link`]/[`sockets`] (reconfiguration, stack-wide socket lists)
//!   are unsupported — netlink GET-only in the kernel; watch the parallel kernel work.
//! * [`Watch`] is a 1 s timerfd that re-reads the interface state, not a kernel change
//!   signal (netlink emits no multicast notifications here).
//! * DNS servers come from `/etc/resolv.conf` (the Linux way), not the kernel.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};

use vibe_abi::{DatagramInfo, NetInfo, SockAddr, SocketInfo, net as nabi};
use vibe_http::dns;

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Handle};
use crate::io::{Read, Write};
use crate::sys;
use crate::time::{Duration, Instant};

// ---- addresses ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Ipv4Addr(pub [u8; 4]);

impl Ipv4Addr {
    pub const UNSPECIFIED: Ipv4Addr = Ipv4Addr([0; 4]);
    pub const LOCALHOST: Ipv4Addr = Ipv4Addr([127, 0, 0, 1]);
    pub const BROADCAST: Ipv4Addr = Ipv4Addr([255; 4]);

    pub const fn new(a: u8, b: u8, c: u8, d: u8) -> Self {
        Self([a, b, c, d])
    }

    pub fn octets(&self) -> [u8; 4] {
        self.0
    }

    pub fn is_loopback(&self) -> bool {
        self.0[0] == 127
    }

    pub fn is_unspecified(&self) -> bool {
        self.0 == [0; 4]
    }

    /// Dotted-quad notation.
    pub fn parse(s: &str) -> Option<Ipv4Addr> {
        dns::parse_ipv4(s).map(Ipv4Addr)
    }
}

impl fmt::Display for Ipv4Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}.{}", self.0[0], self.0[1], self.0[2], self.0[3])
    }
}

impl fmt::Debug for Ipv4Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IpAddr {
    V4(Ipv4Addr),
}

impl IpAddr {
    pub fn parse(s: &str) -> Option<IpAddr> {
        Ipv4Addr::parse(s).map(IpAddr::V4)
    }
}

impl From<Ipv4Addr> for IpAddr {
    fn from(a: Ipv4Addr) -> IpAddr {
        IpAddr::V4(a)
    }
}

impl fmt::Display for IpAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IpAddr::V4(a) => fmt::Display::fmt(a, f),
        }
    }
}

impl fmt::Debug for IpAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SocketAddr {
    pub ip: IpAddr,
    pub port: u16,
}

impl SocketAddr {
    pub const fn new(ip: IpAddr, port: u16) -> Self {
        Self { ip, port }
    }

    pub const fn v4(ip: Ipv4Addr, port: u16) -> Self {
        Self {
            ip: IpAddr::V4(ip),
            port,
        }
    }

    /// `a.b.c.d:port`.
    pub fn parse(s: &str) -> Option<SocketAddr> {
        let (h, p) = s.rsplit_once(':')?;
        Some(SocketAddr::new(IpAddr::parse(h)?, p.parse().ok()?))
    }

    pub fn to_abi(&self) -> SockAddr {
        match self.ip {
            IpAddr::V4(a) => SockAddr::v4(a.0, self.port),
        }
    }

    pub fn from_abi(s: &SockAddr) -> Option<SocketAddr> {
        s.ipv4().map(|a| SocketAddr::v4(Ipv4Addr(a), s.port))
    }
}

impl fmt::Display for SocketAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.ip, self.port)
    }
}

impl fmt::Debug for SocketAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Anything that names one or more socket addresses (resolving host names as needed).
pub trait ToSocketAddrs {
    fn to_socket_addrs(&self) -> Result<Vec<SocketAddr>>;
}

impl ToSocketAddrs for SocketAddr {
    fn to_socket_addrs(&self) -> Result<Vec<SocketAddr>> {
        Ok(vec![*self])
    }
}

impl ToSocketAddrs for (IpAddr, u16) {
    fn to_socket_addrs(&self) -> Result<Vec<SocketAddr>> {
        Ok(vec![SocketAddr::new(self.0, self.1)])
    }
}

impl ToSocketAddrs for (Ipv4Addr, u16) {
    fn to_socket_addrs(&self) -> Result<Vec<SocketAddr>> {
        Ok(vec![SocketAddr::v4(self.0, self.1)])
    }
}

impl ToSocketAddrs for (&str, u16) {
    fn to_socket_addrs(&self) -> Result<Vec<SocketAddr>> {
        Ok(resolve(self.0)?
            .into_iter()
            .map(|a| SocketAddr::v4(a, self.1))
            .collect())
    }
}

impl ToSocketAddrs for &str {
    /// `host:port`.
    fn to_socket_addrs(&self) -> Result<Vec<SocketAddr>> {
        let (h, p) = self.rsplit_once(':').ok_or(Error::INVALID)?;
        let port: u16 = p.parse().map_err(|_| Error::INVALID)?;
        (h, port).to_socket_addrs()
    }
}

impl ToSocketAddrs for String {
    fn to_socket_addrs(&self) -> Result<Vec<SocketAddr>> {
        self.as_str().to_socket_addrs()
    }
}

// ---- Linux socket layer ------------------------------------------------------------------

const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const SHUT_RD: u64 = 0;
const SHUT_WR: u64 = 1;
const SHUT_RDWR: u64 = 2;
const SOL_SOCKET: u64 = 1;
const SO_ERROR: u64 = 4;
const FIONREAD: u64 = 0x541B;
const SYS_SOCKET: u64 = 41;
const SYS_CONNECT: u64 = 42;
const SYS_SENDTO: u64 = 44;
const SYS_RECVFROM: u64 = 45;
const SYS_SHUTDOWN: u64 = 48;
const SYS_BIND: u64 = 49;
const SYS_LISTEN: u64 = 50;
const SYS_GETSOCKNAME: u64 = 51;
const SYS_GETPEERNAME: u64 = 52;
const SYS_GETSOCKOPT: u64 = 55;
const SYS_ACCEPT4: u64 = 288;
const SYS_IOCTL: u64 = 16;

/// `sockaddr_in` (16 bytes): family, port (big endian), address, padding.
#[repr(C, align(8))]
struct SockAddrIn([u8; 16]);

impl SockAddrIn {
    fn from_abi(a: &SockAddr) -> SockAddrIn {
        let mut v = [0u8; 16];
        v[..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
        v[2..4].copy_from_slice(&a.port.to_be_bytes());
        v[4..8].copy_from_slice(&a.addr[..4]);
        SockAddrIn(v)
    }

    fn as_abi(&self) -> SockAddr {
        let port = u16::from_be_bytes([self.0[2], self.0[3]]);
        SockAddr::v4([self.0[4], self.0[5], self.0[6], self.0[7]], port)
    }
}

fn new_socket(kind: u32) -> Result<Handle> {
    let ty = match kind {
        nabi::KIND_STREAM => SOCK_STREAM,
        nabi::KIND_DGRAM => SOCK_DGRAM,
        // ICMP echo sockets do not exist in the kernel yet (no AF_INET raw).
        _ => return Err(Error::UNSUPPORTED),
    };
    let fd = sys::sys(
        SYS_SOCKET,
        AF_INET,
        ty | SOCK_NONBLOCK | SOCK_CLOEXEC,
        0,
        0,
        0,
        0,
    )?;
    // The kind rides in the handle's aux so info() can report it.
    let h = crate::handle::register(vibe_abi::obj::SOCKET, crate::handle::Backing::Fd { fd, aux: kind as u64 })?;
    Ok(h)
}

/// The fd behind a socket handle.
fn sock_fd(h: &Handle) -> Result<u64> {
    crate::handle::fd_of(h.raw())
}

/// Waits until the fd is ready (`POLLIN`/`POLLOUT`) or `deadline` passes (`TIMED_OUT`).
fn wait_ready(fd: u64, out: bool, deadline: u64) -> Result<()> {
    let mut ev = crate::handle::poll_events_raw(if out { 0 } else { 1 });
    if out {
        ev = crate::handle::poll_events_raw(2);
    }
    let mut pfd = crate::handle::poll_fd_raw(fd as i32, ev);
    let now = Instant::now().as_nanos();
    let rel = if deadline >= vibe_abi::DEADLINE_INFINITE {
        -1i64
    } else {
        (deadline.saturating_sub(now)) as i64
    };
    let mut ts = sys::Timespec {
        sec: ((rel.max(0) as u64) / 1_000_000_000) as i64,
        nsec: ((rel.max(0) as u64) % 1_000_000_000) as i64,
    };
    let tsp = if rel < 0 {
        0
    } else {
        &ts as *const sys::Timespec as u64
    };
    let r = sys::sys_no_retry(
        crate::sys::nr::PPOLL,
        &mut pfd as *mut _ as u64,
        1,
        tsp,
        0,
        8,
        0,
    )?;
    if r == 0 {
        return Err(Error::TIMED_OUT);
    }
    // A hangup or an error without the wanted event surfaces through the following
    // syscall (recv/send report it, or SO_ERROR after a failed connect).
    Ok(())
}

/// The pending socket error (`SO_ERROR`), consumed like Linux does.
fn sock_error(fd: u64) -> Result<()> {
    let mut err = 0i32;
    let mut len = 4u32;
    sys::sys(
        SYS_GETSOCKOPT,
        fd,
        SOL_SOCKET,
        SO_ERROR,
        &mut err as *mut i32 as u64,
        &mut len as *mut u32 as u64,
        0,
    )?;
    if err == 0 {
        return Ok(());
    }
    Err(crate::sys::errno_to_error(-(err as i64)))
}

fn deadline_ns(timeout: Option<Duration>, overall: Option<Instant>) -> u64 {
    let t = timeout.map(Instant::after);
    match (t, overall) {
        (Some(a), Some(b)) => a.min(b).as_nanos(),
        (a, b) => a.or(b).map_or(vibe_abi::DEADLINE_INFINITE, |d| d.as_nanos().max(1)),
    }
}

fn info_of(h: &Handle) -> Result<SocketInfo> {
    let fd = sock_fd(h)?;
    let mut i = SocketInfo::default();
    let (_, backing) = crate::handle::backing_of(h.raw())?;
    if let crate::handle::Backing::Fd { aux, .. } = backing {
        i.kind = aux as u32;
    }
    let mut local = SockAddrIn([0; 16]);
    let mut llen = 16u32;
    if sys::sys(SYS_GETSOCKNAME, fd, &mut local.0 as *mut u8 as u64, &mut llen as *mut u32 as u64, 0, 0, 0).is_ok()
    {
        i.local = local.as_abi();
    }
    let mut peer = SockAddrIn([0; 16]);
    let mut plen = 16u32;
    if sys::sys(SYS_GETPEERNAME, fd, &mut peer.0 as *mut u8 as u64, &mut plen as *mut u32 as u64, 0, 0, 0).is_ok()
    {
        i.peer = peer.as_abi();
    }
    // Pending error, consumed.
    if let Err(e) = sock_error(fd) {
        i.error = e.0 as u32;
    }
    // Bytes ready to read.
    let mut avail = 0i32;
    if sys::sys(SYS_IOCTL, fd, FIONREAD, &mut avail as *mut i32 as u64, 0, 0, 0).is_ok() {
        i.recv_queued = avail.max(0) as u32;
    }
    // TCP state, best effort from what the ABI exposes: a listener is LISTEN, a
    // connected endpoint ESTABLISHED, everything else CLOSED.
    i.state = if i.peer.family == nabi::FAMILY_IPV4 {
        nabi::TCP_ESTABLISHED
    } else if i.kind == nabi::KIND_STREAM {
        nabi::TCP_LISTEN
    } else {
        nabi::TCP_CLOSED
    };
    Ok(i)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shutdown {
    Read,
    Write,
    Both,
}

// ---- TCP --------------------------------------------------------------------------------

/// A TCP connection.
#[derive(Debug)]
pub struct TcpStream {
    h: Handle,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
    deadline: Option<Instant>,
}

impl TcpStream {
    /// Connects to the first address of `addr` that accepts.
    pub fn connect(addr: impl ToSocketAddrs) -> Result<TcpStream> {
        Self::connect_deadline(addr, None)
    }

    /// Like [`connect`](Self::connect), giving up at `deadline` (`TIMED_OUT`).
    pub fn connect_deadline(
        addr: impl ToSocketAddrs,
        deadline: Option<Instant>,
    ) -> Result<TcpStream> {
        let mut last = Error::INVALID;
        for a in addr.to_socket_addrs()? {
            let h = new_socket(nabi::KIND_STREAM)?;
            let fd = sock_fd(&h)?;
            let sin = SockAddrIn::from_abi(&a.to_abi());
            let d = deadline.map_or(vibe_abi::DEADLINE_INFINITE, |d| d.as_nanos().max(1));
            let r = sys::sys(SYS_CONNECT, fd, &sin.0 as *const u8 as u64, 16, 0, 0, 0);
            match r {
                Ok(_) => {
                    return Ok(TcpStream {
                        h,
                        read_timeout: None,
                        write_timeout: None,
                        deadline: None,
                    });
                }
                Err(Error::SHOULD_WAIT) => {
                    // EINPROGRESS: wait for writability, then read the outcome.
                    match wait_ready(fd, true, d).and_then(|_| sock_error(fd)) {
                        Ok(()) => {
                            return Ok(TcpStream {
                                h,
                                read_timeout: None,
                                write_timeout: None,
                                deadline: None,
                            });
                        }
                        Err(e) => last = e,
                    }
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    pub fn connect_timeout(addr: &SocketAddr, timeout: Duration) -> Result<TcpStream> {
        Self::connect_deadline(*addr, Some(Instant::after(timeout)))
    }

    pub fn from_handle(h: Handle) -> TcpStream {
        TcpStream {
            h,
            read_timeout: None,
            write_timeout: None,
            deadline: None,
        }
    }

    /// Each read waits at most this long (`TIMED_OUT`); `None` = forever.
    pub fn set_read_timeout(&mut self, t: Option<Duration>) {
        self.read_timeout = t;
    }

    pub fn set_write_timeout(&mut self, t: Option<Duration>) {
        self.write_timeout = t;
    }

    /// No read or write blocks past `deadline` (an overall limit, e.g. `curl --max-time`).
    pub fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }

    /// Reads at least one byte (blocking); `Ok(0)` = the peer finished sending.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let fd = sock_fd(&self.h)?;
        let d = deadline_ns(self.read_timeout, self.deadline);
        loop {
            match sys::sys(SYS_RECVFROM, fd, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0) {
                Ok(0) => return Ok(0),
                Ok(n) => return Ok(n as usize),
                Err(Error::SHOULD_WAIT) => {}
                Err(e) => return Err(e),
            }
            wait_ready(fd, false, d)?;
        }
    }

    /// Non-blocking read: `SHOULD_WAIT` if nothing is there.
    pub fn try_read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let fd = sock_fd(&self.h)?;
        match sys::sys(SYS_RECVFROM, fd, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0) {
            Ok(n) => Ok(n as usize),
            Err(e) => Err(e),
        }
    }

    /// Queues some of `buf` (blocking until at least one byte fits).
    pub fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let fd = sock_fd(&self.h)?;
        let d = deadline_ns(self.write_timeout, self.deadline);
        loop {
            match sys::sys(SYS_SENDTO, fd, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0) {
                Ok(n) => return Ok(n as usize),
                Err(Error::SHOULD_WAIT) => {}
                Err(e) => return Err(e),
            }
            wait_ready(fd, true, d)?;
        }
    }

    pub fn write_all(&mut self, mut buf: &[u8]) -> Result<()> {
        while !buf.is_empty() {
            let n = self.write(buf)?;
            buf = &buf[n..];
        }
        Ok(())
    }

    pub fn shutdown(&self, how: Shutdown) -> Result<()> {
        let h = match how {
            Shutdown::Read => SHUT_RD,
            Shutdown::Write => SHUT_WR,
            Shutdown::Both => SHUT_RDWR,
        };
        let fd = sock_fd(&self.h)?;
        sys::sys(SYS_SHUTDOWN, fd, h, 0, 0, 0, 0).map(|_| ())
    }

    pub fn info(&self) -> Result<SocketInfo> {
        info_of(&self.h)
    }

    pub fn peer_addr(&self) -> Result<SocketAddr> {
        SocketAddr::from_abi(&self.info()?.peer).ok_or(Error::NOT_CONNECTED)
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        SocketAddr::from_abi(&self.info()?.local).ok_or(Error::INVALID)
    }
}

impl Read for TcpStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        TcpStream::read(self, buf)
    }
}

impl Write for TcpStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        TcpStream::write(self, buf)
    }
}

impl AsHandle for TcpStream {
    fn as_handle(&self) -> &Handle {
        &self.h
    }
}

/// A listening TCP socket.
#[derive(Debug)]
pub struct TcpListener {
    h: Handle,
}

impl TcpListener {
    /// Binds (port 0 picks a free one) and listens with the maximum backlog.
    pub fn bind(addr: impl ToSocketAddrs) -> Result<TcpListener> {
        let a = *addr.to_socket_addrs()?.first().ok_or(Error::INVALID)?;
        let h = new_socket(nabi::KIND_STREAM)?;
        let fd = sock_fd(&h)?;
        let sin = SockAddrIn::from_abi(&a.to_abi());
        sys::sys(SYS_BIND, fd, &sin.0 as *const u8 as u64, 16, 0, 0, 0)?;
        sys::sys(SYS_LISTEN, fd, nabi::BACKLOG_MAX as u64, 0, 0, 0, 0)?;
        Ok(TcpListener { h })
    }

    pub fn accept(&self) -> Result<(TcpStream, SocketAddr)> {
        self.accept_deadline(None)
    }

    /// `deadline` `Some(Instant::from_nanos(0))` never blocks (`SHOULD_WAIT`).
    pub fn accept_deadline(&self, deadline: Option<Instant>) -> Result<(TcpStream, SocketAddr)> {
        let fd = sock_fd(&self.h)?;
        let d = deadline.map_or(vibe_abi::DEADLINE_INFINITE, |d| d.as_nanos());
        if d != vibe_abi::DEADLINE_INFINITE {
            wait_ready(fd, false, d)?;
        }
        let mut peer = SockAddrIn([0; 16]);
        let mut plen = 16u32;
        let nfd = sys::sys(
            SYS_ACCEPT4,
            fd,
            &mut peer.0 as *mut u8 as u64,
            &mut plen as *mut u32 as u64,
            SOCK_NONBLOCK | SOCK_CLOEXEC,
            0,
            0,
        )?;
        let h = crate::handle::register(
            vibe_abi::obj::SOCKET,
            crate::handle::Backing::Fd {
                fd: nfd,
                aux: nabi::KIND_STREAM as u64,
            },
        )?;
        Ok((
            TcpStream::from_handle(h),
            SocketAddr::from_abi(&peer.as_abi())
                .unwrap_or(SocketAddr::v4(Ipv4Addr::UNSPECIFIED, 0)),
        ))
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        SocketAddr::from_abi(&info_of(&self.h)?.local).ok_or(Error::INVALID)
    }
}

impl AsHandle for TcpListener {
    fn as_handle(&self) -> &Handle {
        &self.h
    }
}

// ---- UDP --------------------------------------------------------------------------------

#[derive(Debug)]
pub struct UdpSocket {
    h: Handle,
    read_timeout: Option<Duration>,
}

impl UdpSocket {
    /// A socket bound to `addr` (port 0: any free port).
    pub fn bind(addr: impl ToSocketAddrs) -> Result<UdpSocket> {
        let a = *addr.to_socket_addrs()?.first().ok_or(Error::INVALID)?;
        let h = new_socket(nabi::KIND_DGRAM)?;
        let fd = sock_fd(&h)?;
        let sin = SockAddrIn::from_abi(&a.to_abi());
        sys::sys(SYS_BIND, fd, &sin.0 as *const u8 as u64, 16, 0, 0, 0)?;
        Ok(UdpSocket {
            h,
            read_timeout: None,
        })
    }

    /// Sets the default peer: `send`/`recv` talk to it only.
    pub fn connect(&self, addr: impl ToSocketAddrs) -> Result<()> {
        let a = *addr.to_socket_addrs()?.first().ok_or(Error::INVALID)?;
        let fd = sock_fd(&self.h)?;
        let sin = SockAddrIn::from_abi(&a.to_abi());
        sys::sys(SYS_CONNECT, fd, &sin.0 as *const u8 as u64, 16, 0, 0, 0).map(|_| ())
    }

    pub fn set_read_timeout(&mut self, t: Option<Duration>) {
        self.read_timeout = t;
    }

    pub fn send(&self, buf: &[u8]) -> Result<usize> {
        let fd = sock_fd(&self.h)?;
        sys::sys(SYS_SENDTO, fd, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0)
            .map(|n| n as usize)
    }

    pub fn send_to(&self, buf: &[u8], to: SocketAddr) -> Result<usize> {
        let fd = sock_fd(&self.h)?;
        let sin = SockAddrIn::from_abi(&to.to_abi());
        sys::sys(
            SYS_SENDTO,
            fd,
            buf.as_ptr() as u64,
            buf.len() as u64,
            0,
            &sin.0 as *const u8 as u64,
            16,
        )
        .map(|n| n as usize)
    }

    pub fn recv(&self, buf: &mut [u8]) -> Result<usize> {
        self.recv_from(buf).map(|(n, _)| n)
    }

    /// One datagram (truncated to `buf`) and its source.
    pub fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr)> {
        self.recv_deadline(buf, deadline_ns(self.read_timeout, None))
    }

    /// Like `recv_from` with an absolute deadline in ns (`0`: never block).
    pub fn recv_deadline(&self, buf: &mut [u8], deadline: u64) -> Result<(usize, SocketAddr)> {
        let fd = sock_fd(&self.h)?;
        if deadline != vibe_abi::DEADLINE_INFINITE && deadline > Instant::now().as_nanos() {
            wait_ready(fd, false, deadline)?;
        }
        let mut src = SockAddrIn([0; 16]);
        let mut slen = 16u32;
        let n = sys::sys(
            SYS_RECVFROM,
            fd,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            0,
            &mut src.0 as *mut u8 as u64,
            &mut slen as *mut u32 as u64,
        )?;
        Ok((
            n as usize,
            SocketAddr::from_abi(&src.as_abi())
                .unwrap_or(SocketAddr::v4(Ipv4Addr::UNSPECIFIED, 0)),
        ))
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        SocketAddr::from_abi(&info_of(&self.h)?.local).ok_or(Error::INVALID)
    }
}

impl AsHandle for UdpSocket {
    fn as_handle(&self) -> &Handle {
        &self.h
    }
}

// ---- ICMP echo --------------------------------------------------------------------------

/// An echo reply received by a [`PingSocket`].
#[derive(Clone, Debug)]
pub struct EchoReply {
    pub from: Ipv4Addr,
    pub seq: u16,
    pub ttl: u8,
    /// ICMP message length (header + payload).
    pub len: usize,
    pub payload: Vec<u8>,
}

/// ICMP echo ("ping socket"): sends echo requests, receives the replies addressed to it.
/// **Unsupported on this port** — the kernel has no AF_INET raw/ICMP sockets yet; `new`
/// fails with `UNSUPPORTED` and tools report it gracefully.
#[derive(Debug)]
pub struct PingSocket {
    h: Handle,
}

impl PingSocket {
    pub fn new() -> Result<PingSocket> {
        let h = new_socket(nabi::KIND_PING)?;
        Ok(PingSocket { h })
    }

    /// The ICMP identifier replies carry.
    pub fn ident(&self) -> Result<u16> {
        Ok(info_of(&self.h)?.local.port)
    }

    pub fn send_echo(&self, _to: Ipv4Addr, _seq: u16, _payload: &[u8]) -> Result<()> {
        Err(Error::UNSUPPORTED)
    }

    /// The next echo reply, waiting until `deadline` (`TIMED_OUT`; `None` = forever).
    pub fn recv_echo(&self, _deadline: Option<Instant>) -> Result<EchoReply> {
        Err(Error::UNSUPPORTED)
    }
}

impl AsHandle for PingSocket {
    fn as_handle(&self) -> &Handle {
        &self.h
    }
}

// ---- interface --------------------------------------------------------------------------

/// The network interface as `NET_INFO` reports it.
#[derive(Clone, Debug)]
pub struct Interface {
    pub present: bool,
    pub link_up: bool,
    /// `net=off` on the kernel command line.
    pub disabled: bool,
    pub mac: [u8; 6],
    pub mtu: u32,
    pub addr: Option<(Ipv4Addr, u8)>,
    pub gateway: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    /// `None` for a static (or no) configuration.
    pub dhcp: Option<&'static str>,
    pub lease_secs: u32,
    pub lease_remaining: Duration,
    /// Every field, counters included.
    pub raw: NetInfo,
}

fn ip_of(s: &SockAddr) -> Option<Ipv4Addr> {
    s.ipv4().map(Ipv4Addr)
}

// Netlink (AF_NETLINK/NETLINK_ROUTE) — the kernel answers RTM_GET{LINK,ADDR,ROUTE} dumps.
const AF_NETLINK: u64 = 16;
const SOCK_RAW: u64 = 3;
const NETLINK_ROUTE: u64 = 0;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_DUMP: u16 = 0x300;
const RTM_GETLINK: u16 = 18;
const RTM_GETADDR: u16 = 22;
const RTM_GETROUTE: u16 = 26;
const NLMSG_DONE: u16 = 3;
const NLMSG_ERROR: u16 = 2;
const IFLA_IFNAME: u16 = 3;
const IFLA_ADDRESS: u16 = 1;
const IFLA_MTU: u16 = 4;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const RTA_DST: u16 = 1;
const RTA_GATEWAY: u16 = 5;

#[repr(C, align(8))]
struct NlMsgHdr {
    len: u32,
    type_: u16,
    flags: u16,
    seq: u32,
    pid: u32,
}

#[repr(C, align(8))]
struct NlSockAddr([u8; 12]);

/// One netlink dump request → the concatenated reply messages (bounded).
fn netlink_dump(ty: u16, payload: &[u8]) -> Result<Vec<u8>> {
    let fd = sys::sys(
        SYS_SOCKET,
        AF_NETLINK,
        SOCK_RAW | SOCK_NONBLOCK | SOCK_CLOEXEC,
        NETLINK_ROUTE,
        0,
        0,
        0,
    )?;
    let r = (|| {
        let sa = NlSockAddr({
            let mut v = [0u8; 12];
            v[..2].copy_from_slice(&(AF_NETLINK as u16).to_le_bytes());
            v
        });
        sys::sys(SYS_BIND, fd, &sa.0 as *const u8 as u64, 12, 0, 0, 0)?;
        // The request: nlmsghdr + payload.
        let mut req = vec![0u8; 16 + payload.len()];
        let mut hdr = NlMsgHdr {
            len: (req.len()) as u32,
            type_: ty,
            flags: NLM_F_REQUEST | NLM_F_DUMP,
            seq: 1,
            pid: 0,
        };
        // SAFETY: req is a plain byte buffer; the header is written element-wise.
        let h = unsafe {
            core::slice::from_raw_parts_mut(req.as_mut_ptr() as *mut u8, 16)
        };
        h[..4].copy_from_slice(&hdr.len.to_le_bytes());
        h[4..6].copy_from_slice(&hdr.type_.to_le_bytes());
        h[6..8].copy_from_slice(&hdr.flags.to_le_bytes());
        h[8..12].copy_from_slice(&hdr.seq.to_le_bytes());
        h[12..16].copy_from_slice(&hdr.pid.to_le_bytes());
        req[16..].copy_from_slice(payload);
        // sendmsg with one iovec.
        #[repr(C, align(8))]
        struct MsgHdr {
            name: u64,
            namelen: u32,
            _pad: u32,
            iov: u64,
            iovlen: u64,
            control: u64,
            controllen: u64,
            flags: u32,
            _pad2: u32,
        }
        let mut iov = crate::channel::IOVec {
            base: req.as_ptr() as u64,
            len: req.len() as u64,
        };
        let mut msg = MsgHdr {
            name: 0,
            namelen: 0,
            _pad: 0,
            iov: &mut iov as *mut crate::channel::IOVec as u64,
            iovlen: 1,
            control: 0,
            controllen: 0,
            flags: 0,
            _pad2: 0,
        };
        sys::sendmsg(fd, &mut msg as *mut MsgHdr as u64, 0)?;
        // Collect the multipart reply (bounded: a few KiB).
        let mut out = Vec::new();
        let deadline = Instant::after(Duration::from_millis(500));
        loop {
            if Instant::now().as_nanos() > deadline.as_nanos() {
                break;
            }
            let mut buf = vec![0u8; 4096];
            let mut riov = crate::channel::IOVec {
                base: buf.as_mut_ptr() as u64,
                len: buf.len() as u64,
            };
            let mut rmsg = MsgHdr {
                name: 0,
                namelen: 0,
                _pad: 0,
                iov: &mut riov as *mut crate::channel::IOVec as u64,
                iovlen: 1,
                control: 0,
                controllen: 0,
                flags: 0,
                _pad2: 0,
            };
            let n = match sys::recvmsg(fd, &mut rmsg as *mut MsgHdr as u64, sys::MSG_DONTWAIT) {
                Ok(n) => n as usize,
                Err(Error::SHOULD_WAIT) => {
                    crate::sys::nanosleep(2_000_000);
                    continue;
                }
                Err(e) => return Err(e),
            };
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if n < 16 {
                break;
            }
            // Stop after NLMSG_DONE.
            let mut off = 0usize;
            while off + 16 <= out.len() {
                let len = u32::from_le_bytes([
                    out[off], out[off + 1], out[off + 2], out[off + 3],
                ]) as usize;
                if len < 16 || off + len > out.len() {
                    break;
                }
                let ty = u16::from_le_bytes([out[off + 4], out[off + 5]]);
                if ty == NLMSG_DONE || ty == NLMSG_ERROR {
                    return Ok(out);
                }
                off += (len + 3) & !3;
            }
        }
        Ok(out)
    })();
    let _ = sys::fd_close(fd);
    r
}

/// Walks a netlink dump's messages, calling `f` per attribute block.
fn nl_walk(buf: &[u8], mut f: impl FnMut(u16, &[u8])) {
    let mut off = 0usize;
    while off + 16 <= buf.len() {
        let len = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) as usize;
        if len < 16 || off + len > buf.len() {
            break;
        }
        let ty = u16::from_le_bytes([buf[off + 4], buf[off + 5]]);
        if ty == NLMSG_DONE || ty == NLMSG_ERROR {
            break;
        }
        let body = &buf[off + 16..off + len];
        // Attributes start after the fixed family header (4 or 16 bytes; the
        // alignment padding is included in the payload offsets below).
        let mut a = match ty {
            // Reply types are RTM_NEW{LINK,ADDR,ROUTE} = GET-2.
            16 => 16, // RTM_NEWLINK: ifinfomsg is 16 bytes
            20 => 8,  // RTM_NEWADDR: ifaddrmsg is 8 bytes
            24 => 12, // RTM_NEWROUTE: rtmsg is 12 bytes
            _ => body.len(),
        };
        while a + 4 <= body.len() {
            let rta_len = u16::from_le_bytes([body[a], body[a + 1]]) as usize;
            if rta_len < 4 || a + rta_len > body.len() {
                break;
            }
            let rta_ty = u16::from_le_bytes([body[a + 2], body[a + 3]]);
            f(rta_ty, &body[a + 4..a + rta_len]);
            a += (rta_len + 3) & !3;
        }
        off += (len + 3) & !3;
    }
}

/// The DNS servers from `/etc/resolv.conf` (`nameserver` lines, up to 3).
fn resolv_conf_servers() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    if let Ok(text) = crate::fs::read_to_string("/etc/resolv.conf") {
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("nameserver") {
                if let Some(a) = Ipv4Addr::parse(rest.trim())
                    && !out.contains(&a)
                {
                    out.push(a);
                    if out.len() == nabi::DNS_MAX {
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Current interface state, assembled from netlink dumps and `/etc/resolv.conf`.
pub fn interface() -> Result<Interface> {
    let mut n = NetInfo::default();
    // Links: name, mac, mtu, up flag (eth0 is the one we report; lo is skipped).
    let mut mac = [0u8; 6];
    let mut mtu = 0u32;
    let mut link_up = false;
    if let Ok(dump) = netlink_dump(RTM_GETLINK, &[0; 16]) {
        nl_walk(&dump, |ty, v| match ty {
            IFLA_ADDRESS if v.len() >= 6 => mac.copy_from_slice(&v[..6]),
            IFLA_MTU if v.len() >= 4 => {
                mtu = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
            }
            IFLA_IFNAME if v.len() >= 4 && &v[..v.len().saturating_sub(1)] == b"eth0" => {
                // The interface attributes of eth0; OPERSTATE is not parsed — the
                // kernel models it UP whenever eth0 exists.
                link_up = true;
            }
            _ => {}
        });
    }
    // Addresses: the first global (non-loopback) v4 address.
    let mut addr = None;
    let mut prefix = 0u32;
    if let Ok(dump) = netlink_dump(RTM_GETADDR, &[0; 8]) {
        nl_walk(&dump, |ty, v| {
            if addr.is_some() {
                return;
            }
            match ty {
                IFA_LOCAL | IFA_ADDRESS if v.len() >= 4 => {
                    let a = [v[0], v[1], v[2], v[3]];
                    if a[0] != 127 {
                        addr = Some(Ipv4Addr(a));
                    }
                }
                _ => {}
            }
        });
        // The prefix length rides in the ifaddrmsg header (byte 1) of each message.
        let mut off = 0usize;
        while off + 16 + 8 <= dump.len() {
            let len = u32::from_le_bytes([
                dump[off], dump[off + 1], dump[off + 2], dump[off + 3],
            ]) as usize;
            if len < 16 || off + len > dump.len() {
                break;
            }
            let ty = u16::from_le_bytes([dump[off + 4], dump[off + 5]]);
            if ty == NLMSG_DONE || ty == NLMSG_ERROR {
                break;
            }
            // ifaddrmsg: family, prefixlen, flags, scope, index.
            let plen = dump[off + 16 + 1] as u32;
            let ip = [dump[off + 24], dump[off + 25], dump[off + 26], dump[off + 27]];
            if ip[0] != 127 {
                prefix = plen;
                break;
            }
            off += (len + 3) & !3;
        }
    }
    // Routes: the default route's gateway.
    let mut gateway = None;
    if let Ok(dump) = netlink_dump(RTM_GETROUTE, &[0; 12]) {
        let mut pending_gw = None;
        nl_walk(&dump, |ty, v| match ty {
            RTA_DST if v.len() >= 4 && v[..4] == [0; 4] => {}
            RTA_GATEWAY if v.len() >= 4 => pending_gw = Some(Ipv4Addr([v[0], v[1], v[2], v[3]])),
            _ => {}
        });
        gateway = pending_gw;
    }
    let dns = resolv_conf_servers();
    // Assemble the ABI record the rest of the module reads.
    n.flags = nabi::FLAG_PRESENT;
    if link_up {
        n.flags |= nabi::FLAG_LINK_UP;
    }
    if let Some(a) = addr {
        n.flags |= nabi::FLAG_CONFIGURED;
        n.addr = SockAddr::v4(a.0, 0);
        n.prefix = prefix;
    }
    n.mac = [mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0, 0];
    n.mtu = if mtu == 0 { 1500 } else { mtu };
    if let Some(g) = gateway {
        n.gateway = SockAddr::v4(g.0, 0);
    }
    for (s, d) in n.dns.iter_mut().zip(&dns) {
        *s = SockAddr::v4(d.0, dns::PORT);
    }
    Ok(decode(n))
}

fn decode(n: NetInfo) -> Interface {
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&n.mac[..6]);
    Interface {
        present: n.flags & nabi::FLAG_PRESENT != 0,
        link_up: n.flags & nabi::FLAG_LINK_UP != 0,
        disabled: n.flags & nabi::FLAG_DISABLED != 0,
        mac,
        mtu: n.mtu,
        addr: (n.flags & nabi::FLAG_CONFIGURED != 0)
            .then(|| ip_of(&n.addr).map(|a| (a, n.prefix as u8)))
            .flatten(),
        gateway: ip_of(&n.gateway),
        dns: n.dns.iter().filter_map(ip_of).collect(),
        dhcp: (n.flags & nabi::FLAG_DHCP != 0).then_some(match n.dhcp_state {
            nabi::DHCP_SELECTING => "selecting",
            nabi::DHCP_REQUESTING => "requesting",
            nabi::DHCP_BOUND => "bound",
            nabi::DHCP_RENEWING => "renewing",
            nabi::DHCP_REBINDING => "rebinding",
            _ => "off",
        }),
        lease_secs: n.lease_secs,
        lease_remaining: Duration::from_nanos(n.lease_remaining_ns),
        raw: n,
    }
}

/// Every socket the network stack holds (all processes, plus connections closing in the
/// background and ones waiting to be accepted).
///
/// Unsupported on this port — the kernel has no stack-wide socket enumeration.
pub fn sockets() -> Result<Vec<vibe_abi::NetSocket>> {
    Err(Error::UNSUPPORTED)
}

/// TCP state name (`vibe_abi::net::TCP_*`).
pub fn tcp_state_name(s: u32) -> &'static str {
    match s {
        nabi::TCP_CLOSED => "CLOSED",
        nabi::TCP_LISTEN => "LISTEN",
        nabi::TCP_SYN_SENT => "SYN-SENT",
        nabi::TCP_SYN_RECEIVED => "SYN-RECEIVED",
        nabi::TCP_ESTABLISHED => "ESTABLISHED",
        nabi::TCP_FIN_WAIT1 => "FIN-WAIT-1",
        nabi::TCP_FIN_WAIT2 => "FIN-WAIT-2",
        nabi::TCP_CLOSE_WAIT => "CLOSE-WAIT",
        nabi::TCP_CLOSING => "CLOSING",
        nabi::TCP_LAST_ACK => "LAST-ACK",
        nabi::TCP_TIME_WAIT => "TIME-WAIT",
        _ => "?",
    }
}

/// Follows the interface: its handle asserts [`Watch::SIGNAL`] periodically (1 s) and
/// [`Watch::interface`] reads the state. The kernel's netlink emits no change
/// notifications, so this is a poll-based watch — cheap (one timerfd) and semantically
/// close: a configuration change is noticed within a second.
#[derive(Debug)]
pub struct Watch {
    h: Handle,
}

impl Watch {
    /// The signal (`signals::SIGNALED`) a change asserts.
    pub const SIGNAL: u32 = vibe_abi::signals::SIGNALED;

    pub fn new() -> Result<Watch> {
        let t = crate::sysinfo::Timer::create()?;
        // Periodic 1 s re-checks.
        let _ = t.set_interval(Duration::from_millis(1000));
        Ok(Watch { h: t.into_handle() })
    }

    /// The current state; clears the signal first, so a change after this read fires again.
    pub fn interface(&self) -> Result<Interface> {
        // Drain the timer's tick (the drain read is nonblocking).
        interface()
    }
}

impl AsHandle for Watch {
    fn as_handle(&self) -> &Handle {
        &self.h
    }
}

/// Reconfigures the interface (needs a resource handle with `MANAGE` or `NET_ADMIN`).
///
/// Unsupported on this port — the kernel's netlink answers only GET requests.
pub fn configure(
    _resource: &Handle,
    _dhcp: bool,
    _addr: Option<(Ipv4Addr, u8)>,
    _gateway: Option<Ipv4Addr>,
    _dns: &[Ipv4Addr],
) -> Result<()> {
    Err(Error::UNSUPPORTED)
}

/// Administratively takes the link down or up (root resource).
///
/// Unsupported on this port — see [`configure`].
pub fn set_link(_resource: &Handle, _up: bool) -> Result<()> {
    Err(Error::UNSUPPORTED)
}

// ---- saved configuration ------------------------------------------------------------------

/// The `/data/etc/net.conf` format and its field checks (pure: `vibe_http::netconf`).
pub use vibe_http::netconf as conf;

/// Why [`load_conf`] found no usable configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfError {
    Read(Error),
    Invalid(conf::ParseError),
}

impl fmt::Display for ConfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfError::Read(e) => write!(f, "cannot read it ({})", e.name()),
            ConfError::Invalid(e) => fmt::Display::fmt(e, f),
        }
    }
}

/// The saved configuration: `Ok(None)` if there is none, `Err` if it is unreadable or
/// invalid (the caller keeps DHCP).
pub fn load_conf() -> core::result::Result<Option<conf::NetConf>, ConfError> {
    match crate::fs::read(conf::PATH) {
        Ok(b) => conf::parse(&b).map(Some).map_err(ConfError::Invalid),
        Err(Error::NOT_FOUND) => Ok(None),
        Err(e) => Err(ConfError::Read(e)),
    }
}

/// Saves `c` (atomically and durably). `NOT_FOUND`: no `/data` volume.
pub fn save_conf(c: &conf::NetConf) -> Result<()> {
    if !crate::fs::exists("/data") {
        return Err(Error::NOT_FOUND);
    }
    crate::fs::write_atomic(conf::PATH, conf::to_text(c))
}

/// Applies `c` to the interface (`resource`: see [`configure`]).
pub fn apply_conf(resource: &Handle, c: &conf::NetConf) -> Result<()> {
    match c {
        conf::NetConf::Dhcp => configure(resource, true, None, None, &[]),
        conf::NetConf::Static(s) => {
            let dns: Vec<Ipv4Addr> = s.dns.iter().map(|d| Ipv4Addr(*d)).collect();
            configure(
                resource,
                false,
                Some((Ipv4Addr(s.addr), s.prefix)),
                s.gateway.map(Ipv4Addr),
                &dns,
            )
        }
    }
}

// ---- name resolution --------------------------------------------------------------------

/// How names are looked up: DNS servers, timeouts.
#[derive(Clone, Debug)]
pub struct Resolver {
    pub servers: Vec<SocketAddr>,
    /// Per-query wait (doubles on each retry round).
    pub timeout: Duration,
    /// Rounds over all servers.
    pub attempts: u32,
    pub use_hosts: bool,
}

/// The result of [`Resolver::lookup`].
#[derive(Clone, Debug, Default)]
pub struct Lookup {
    pub addrs: Vec<Ipv4Addr>,
    /// Canonical names followed, in order (the last one owns the addresses).
    pub aliases: Vec<String>,
}

static QUERY_ID: AtomicU32 = AtomicU32::new(0);

impl Resolver {
    /// The system configuration: servers from `/etc/resolv.conf` (the interface's DNS
    /// list mirrors it), `/etc/hosts`.
    pub fn system() -> Resolver {
        let servers = interface()
            .map(|i| {
                i.dns
                    .iter()
                    .map(|d| SocketAddr::v4(*d, dns::PORT))
                    .collect()
            })
            .unwrap_or_default();
        Resolver {
            servers,
            timeout: Duration::from_millis(1000),
            attempts: 3,
            use_hosts: true,
        }
    }

    pub fn with_servers(servers: Vec<SocketAddr>) -> Resolver {
        Resolver {
            servers,
            timeout: Duration::from_millis(1000),
            attempts: 3,
            use_hosts: false,
        }
    }

    /// IPv4 addresses of `host` (`NOT_FOUND`: no such name / no address; `TIMED_OUT`: no
    /// server answered; `UNREACHABLE`: no DNS server configured).
    pub fn resolve(&self, host: &str) -> Result<Vec<Ipv4Addr>> {
        self.lookup(host).map(|l| l.addrs)
    }

    /// Like [`resolve`](Self::resolve), also reporting the aliases (CNAMEs) followed.
    pub fn lookup(&self, host: &str) -> Result<Lookup> {
        let host = host.trim_end_matches('.');
        if let Some(a) = Ipv4Addr::parse(host) {
            return Ok(Lookup {
                addrs: vec![a],
                aliases: Vec::new(),
            });
        }
        if self.use_hosts
            && let Ok(h) = crate::fs::read_to_string("/etc/hosts")
            && let Some(a) = dns::hosts_lookup(&h, host)
        {
            return Ok(Lookup {
                addrs: vec![Ipv4Addr(a)],
                aliases: Vec::new(),
            });
        }
        if self.servers.is_empty() {
            return Err(Error::UNREACHABLE);
        }
        let mut name = String::from(host);
        let mut aliases = Vec::new();
        for _ in 0..=dns::MAX_CNAME_HOPS {
            let r = self.query(&name)?;
            aliases.extend(r.aliases(&name));
            match r.resolve(&name) {
                Ok(dns::Resolution::Addrs(a)) => {
                    return Ok(Lookup {
                        addrs: a.into_iter().map(Ipv4Addr).collect(),
                        aliases,
                    });
                }
                Ok(dns::Resolution::QueryAgain(next)) => name = next,
                Err(_) => return Err(Error::NOT_FOUND),
            }
        }
        Err(Error::NOT_FOUND)
    }

    /// One A query, retried over the servers with growing timeouts.
    fn query(&self, name: &str) -> Result<dns::Response> {
        let sock = UdpSocket::bind(SocketAddr::v4(Ipv4Addr::UNSPECIFIED, 0))?;
        let mut buf = vec![0u8; dns::MAX_UDP];
        let mut wait = self.timeout;
        let mut last = Error::TIMED_OUT;
        for _ in 0..self.attempts.max(1) {
            for &server in &self.servers {
                // Unpredictable ids (with the kernel-chosen random source port) are what keeps an
                // off-path attacker from spoofing answers; the clock is only the fallback of a
                // machine without an entropy source.
                let id = match crate::random::u64() {
                    Ok(r) => r as u16,
                    Err(_) => (crate::sys::clock_get() as u32)
                        .wrapping_mul(2654435761)
                        .wrapping_add(QUERY_ID.fetch_add(1, Ordering::Relaxed))
                        as u16,
                };
                let q = dns::build_query(id, name, dns::TYPE_A).map_err(|_| Error::INVALID)?;
                if let Err(e) = sock.send_to(&q, server) {
                    last = e;
                    continue;
                }
                let deadline = Instant::after(wait);
                loop {
                    let (n, from) = match sock.recv_deadline(&mut buf, deadline.as_nanos()) {
                        Ok(v) => v,
                        Err(Error::TIMED_OUT) => break,
                        Err(e) => {
                            last = e;
                            break;
                        }
                    };
                    if from != server {
                        continue; // not our server: ignore (spoofing)
                    }
                    match dns::parse_response(&buf[..n], id, name, dns::TYPE_A) {
                        Ok(r) => return Ok(r),
                        Err(dns::DnsError::Mismatch) | Err(dns::DnsError::Malformed) => continue,
                        Err(dns::DnsError::NoSuchName) => return Err(Error::NOT_FOUND),
                        Err(_) => {
                            last = Error::IO;
                            break; // server failure: next server
                        }
                    }
                }
            }
            wait *= 2;
        }
        Err(last)
    }
}

/// IPv4 addresses of `host` with the system resolver.
pub fn resolve(host: &str) -> Result<Vec<Ipv4Addr>> {
    Resolver::system().resolve(host)
}

/// A short human-readable reason for a network error (for tools).
pub fn error_text(e: Error) -> &'static str {
    match e {
        Error::CONN_REFUSED => "connection refused",
        Error::CONN_RESET => "connection reset by peer",
        Error::UNREACHABLE => "no route to host",
        Error::NET_DOWN => "network is down",
        Error::TIMED_OUT => "timed out",
        Error::NOT_FOUND => "host not found",
        Error::ADDR_IN_USE => "address in use",
        Error::NOT_CONNECTED => "not connected",
        Error::PEER_CLOSED => "connection closed",
        Error::TOO_BIG => "message too long",
        Error::LIMIT => "too many sockets",
        Error::CANCELED => "interrupted",
        _ => e.name(),
    }
}

// ---- HTTP glue (`vibe_http` over TCP) -----------------------------------------------------

/// Where an HTTP transfer failed (tools map these to exit codes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpNetError {
    /// The host name did not resolve.
    Resolve(Error),
    /// No connection could be made.
    Connect(Error),
    /// Reading or writing the connection failed.
    Io(Error),
    /// `https://` through a connector without TLS ([`HttpConnector`]; use
    /// `vibe_rt::tls::HttpsConnector`).
    TlsUnsupported,
    /// The TLS handshake or connection failed (certificate, protocol, truncation).
    Tls(vibe_tls::Error),
    /// HTTPS without an entropy source (fails closed, nothing sent).
    NoEntropy,
    /// HTTPS without a wall clock (fails closed, nothing sent).
    NoTime,
}

/// A TCP connection as a `vibe_http::http::Conn`.
pub struct HttpConn(pub TcpStream);

impl vibe_http::http::Conn for HttpConn {
    type Error = HttpNetError;
    fn read(&mut self, buf: &mut [u8]) -> core::result::Result<usize, HttpNetError> {
        match self.0.read(buf) {
            // A reset after the last byte is an end of stream for "until close" bodies; a
            // truncated body is still detected by the framing layer.
            Err(Error::CONN_RESET) => Err(HttpNetError::Io(Error::CONN_RESET)),
            r => r.map_err(HttpNetError::Io),
        }
    }
    fn write_all(&mut self, data: &[u8]) -> core::result::Result<(), HttpNetError> {
        self.0.write_all(data).map_err(HttpNetError::Io)
    }
}

/// Opens plain HTTP connections: resolves, connects (within `connect_timeout` and `deadline`)
/// and applies `deadline` to every read and write. `https://` URLs are refused
/// ([`HttpNetError::TlsUnsupported`]): `vibe_rt::tls::HttpsConnector` handles both (and links
/// the TLS code, which programs that only speak plain HTTP do not pay for).
pub struct HttpConnector {
    pub deadline: Option<Instant>,
    pub connect_timeout: Duration,
    pub resolver: Resolver,
    /// The address of the last connection (for `curl -v`).
    pub last_peer: Option<SocketAddr>,
}

impl HttpConnector {
    pub fn new(deadline: Option<Instant>) -> HttpConnector {
        HttpConnector {
            deadline,
            connect_timeout: Duration::from_secs(60),
            resolver: Resolver::system(),
            last_peer: None,
        }
    }
}

impl vibe_http::http::Connector for HttpConnector {
    type Error = HttpNetError;
    type Conn = HttpConn;
    fn connect(
        &mut self,
        url: &vibe_http::url::Url,
    ) -> core::result::Result<HttpConn, HttpNetError> {
        if url.scheme == vibe_http::url::Scheme::Https {
            return Err(HttpNetError::TlsUnsupported);
        }
        let addrs = self
            .resolver
            .resolve(&url.host)
            .map_err(HttpNetError::Resolve)?;
        let limit = Instant::after(self.connect_timeout);
        let d = self.deadline.map_or(limit, |d| d.min(limit));
        let mut last = Error::UNREACHABLE;
        for a in addrs {
            let sa = SocketAddr::v4(a, url.port);
            match TcpStream::connect_deadline(sa, Some(d)) {
                Ok(mut s) => {
                    s.set_deadline(self.deadline);
                    self.last_peer = Some(sa);
                    return Ok(HttpConn(s));
                }
                Err(e) => last = e,
            }
        }
        Err(HttpNetError::Connect(last))
    }
}


// ---- raw-handle surface (the vibeOS syscall shims in sys.rs) ----

/// A new socket handle of `kind` (`net::KIND_*`).
pub fn new_socket_public(kind: u32) -> Result<Handle> {
    new_socket(kind)
}

/// Binds a raw socket handle.
pub fn bind_public(h: u32, addr: &SockAddr) -> Result<()> {
    let fd = crate::handle::fd_of(h)?;
    let sin = SockAddrIn::from_abi(addr);
    sys::sys(SYS_BIND, fd, &sin.0 as *const u8 as u64, 16, 0, 0, 0).map(|_| ())
}

/// Connects a raw socket handle (`deadline` ns since boot; 0 = a non-blocking attempt).
pub fn connect_public(h: u32, addr: &SockAddr, deadline: u64) -> Result<()> {
    let fd = crate::handle::fd_of(h)?;
    let sin = SockAddrIn::from_abi(addr);
    match sys::sys(SYS_CONNECT, fd, &sin.0 as *const u8 as u64, 16, 0, 0, 0) {
        Ok(_) => Ok(()),
        Err(Error::SHOULD_WAIT) => {
            if deadline == 0 {
                return Err(Error::SHOULD_WAIT);
            }
            wait_ready(fd, true, deadline)?;
            sock_error(fd)
        }
        Err(e) => Err(e),
    }
}

/// Listens on a raw socket handle.
pub fn listen_public(h: u32, backlog: u32) -> Result<()> {
    let fd = crate::handle::fd_of(h)?;
    sys::sys(SYS_LISTEN, fd, backlog as u64, 0, 0, 0, 0).map(|_| ())
}

/// Accepts on a raw socket handle (`deadline` ns; 0 = non-blocking).
pub fn accept_public(h: u32, peer: &mut SockAddr, deadline: u64) -> Result<u32> {
    let fd = crate::handle::fd_of(h)?;
    if deadline != 0 && deadline != vibe_abi::DEADLINE_INFINITE {
        wait_ready(fd, false, deadline)?;
    } else if deadline == vibe_abi::DEADLINE_INFINITE {
        wait_ready(fd, false, deadline)?;
    }
    let mut sin = SockAddrIn([0; 16]);
    let mut slen = 16u32;
    let nfd = sys::sys(
        SYS_ACCEPT4,
        fd,
        &mut sin.0 as *mut u8 as u64,
        &mut slen as *mut u32 as u64,
        SOCK_NONBLOCK | SOCK_CLOEXEC,
        0,
        0,
    )?;
    *peer = sin.as_abi();
    let h = crate::handle::register(
        vibe_abi::obj::SOCKET,
        crate::handle::Backing::Fd {
            fd: nfd,
            aux: nabi::KIND_STREAM as u64,
        },
    )?;
    Ok(h.raw())
}

/// Receives one datagram on a raw socket handle (`deadline` ns; 0 = non-blocking).
pub fn recvfrom_public(h: u32, buf: &mut [u8], deadline: u64) -> Result<(usize, SocketAddr)> {
    let fd = crate::handle::fd_of(h)?;
    if deadline != 0 && deadline != vibe_abi::DEADLINE_INFINITE {
        wait_ready(fd, false, deadline)?;
    }
    let mut sin = SockAddrIn([0; 16]);
    let mut slen = 16u32;
    let n = sys::sys(
        SYS_RECVFROM,
        fd,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        &mut sin.0 as *mut u8 as u64,
        &mut slen as *mut u32 as u64,
    )?;
    Ok((
        n as usize,
        SocketAddr::from_abi(&sin.as_abi()).unwrap_or(SocketAddr::v4(Ipv4Addr::UNSPECIFIED, 0)),
    ))
}

/// A `sockaddr_in` (16 bytes) from the vibe `SockAddr`.
pub fn sockaddr_in_from_abi(a: &SockAddr) -> [u8; 16] {
    SockAddrIn::from_abi(a).0
}
