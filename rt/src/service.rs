//! Named services: `register` a name and accept connections, or `connect` to a name.
//!
//! vibeOS keeps a service registry in the kernel. Here a service is an `AF_UNIX` listening
//! socket in the abstract namespace (`@rustuxos/<name>`) — no writable filesystem needed and
//! the name never collides with real paths. The peer pid comes from `SO_PEERCRED`, matching
//! the `(Channel, pid)` shape vibeOS servers use.
//!
//! ```ignore
//! // server
//! let l = service::register("compositor")?;
//! loop { let (ch, client_pid) = l.accept()?; /* serve ch */ }
//! // client
//! let ch = service::connect("compositor")?;
//! ```

use alloc::vec::Vec;

use vibe_abi::{obj, signals};

use crate::channel::Channel;
use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle};
use crate::sys;
use crate::time::Instant;

const AF_UNIX: u64 = 1;
const SOCK_SEQPACKET: u64 = 5;
const SOCK_STREAM: u64 = 1;
const SOCK_CLOEXEC: u64 = 0o2000000;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOL_SOCKET: u64 = 1;
const SO_PEERCRED: u64 = 17;

/// A registered service name; closing it unregisters the name.
#[derive(Debug)]
pub struct Listener(Handle);

/// Builds the abstract socket address for `name`: `\0rustuxos/<name>` in a sockaddr_un
/// (108 bytes of path). Returns the bytes and the address length.
fn addr_for(name: &str) -> ([u8; 110], usize) {
    let mut a = [0u8; 110];
    // sun_family = AF_UNIX (u16)
    a[0] = AF_UNIX as u8;
    // abstract namespace: first path byte is NUL
    let full = b"rustuxos/";
    a[2] = 0;
    a[3..3 + full.len()].copy_from_slice(full);
    let nb = name.as_bytes();
    let n = nb.len().min(100 - full.len());
    a[3 + full.len()..3 + full.len() + n].copy_from_slice(&nb[..n]);
    let len = 3 + full.len() + n;
    (a, len)
}

pub fn register(name: &str) -> Result<Listener> {
    if name.is_empty() || name.len() > 64 || name.contains(['/', '\0']) {
        return Err(Error::INVALID);
    }
    let fd = sys::socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0)?;
    let (addr, len) = addr_for(name);
    if let Err(e) = sys::bind(fd, addr.as_ptr() as u64, len as u64) {
        let _ = sys::fd_close(fd);
        return Err(e);
    }
    if let Err(e) = sys::listen(fd, 16) {
        let _ = sys::fd_close(fd);
        return Err(e);
    }
    // Nonblocking: the compositor's accept loop must never park the desktop on a
    // drained backlog (the kernel's accept4 refuses SOCK_NONBLOCK, so fcntl it is).
    if let Ok(fl) = sys::fcntl(fd, sys::fcntl::F_GETFL, 0) {
        let _ = sys::fcntl(fd, sys::fcntl::F_SETFL, fl | sys::open_flags::O_NONBLOCK);
    }
    crate::handle::register(obj::CHANNEL, Backing::Fd { fd, aux: 0 }).map(Listener)
}

pub fn connect(name: &str) -> Result<Channel> {
    if name.is_empty() || name.len() > 64 || name.contains(['/', '\0']) {
        return Err(Error::INVALID);
    }
    let fd = sys::socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0)?;
    let (addr, len) = addr_for(name);
    if let Err(e) = sys::connect(fd, addr.as_ptr() as u64, len as u64) {
        let _ = sys::fd_close(fd);
        return Err(e);
    }
    let h = crate::handle::register(obj::CHANNEL, Backing::Fd { fd, aux: 0 })?;
    Ok(Channel::from_handle(h))
}

impl Listener {
    /// Next pending connection without blocking: `(channel, client pid)`.
    pub fn try_accept(&self) -> Result<(Channel, u64)> {
        let fd = crate::handle::fd_of(self.0.raw())?;
        // SOCK_CLOEXEC only: the kernel refuses SOCK_NONBLOCK here (no nonblocking
        // accept4); the accepted socket is made nonblocking below instead.
        let cfd = sys::accept4(fd, 0, 0, SOCK_CLOEXEC)?;
        if let Ok(fl) = sys::fcntl(cfd, sys::fcntl::F_GETFL, 0) {
            let _ = sys::fcntl(cfd, sys::fcntl::F_SETFL, fl | sys::open_flags::O_NONBLOCK);
        }
        // Peer credentials: pid is the first u32 of struct ucred.
        let mut ucred = [0u32; 3];
        let mut len = 12u32;
        let pid = match sys::getsockopt(
            cfd,
            SOL_SOCKET,
            SO_PEERCRED,
            ucred.as_mut_ptr() as u64,
            &mut len as *mut u32 as u64,
        ) {
            Ok(_) => ucred[0] as u64,
            Err(_) => 0,
        };
        let h = crate::handle::register(obj::CHANNEL, Backing::Fd { fd: cfd, aux: 0 })?;
        Ok((Channel::from_handle(h), pid))
    }

    /// Waits for the next connection.
    pub fn accept(&self) -> Result<(Channel, u64)> {
        self.accept_deadline(None)
    }

    pub fn accept_deadline(&self, deadline: Option<Instant>) -> Result<(Channel, u64)> {
        loop {
            match self.try_accept() {
                Err(Error::SHOULD_WAIT) => {
                    self.0.wait(signals::READABLE, deadline)?;
                }
                r => return r,
            }
        }
    }
}

impl AsHandle for Listener {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}

// SOCK_STREAM is not used by services (seqpacket carries the channel envelope) but referenced
// by `net`; keep the constant visible inside the crate.
pub(crate) const STREAM_TYPE: u64 = SOCK_STREAM;

// Silence unused warnings for socket type constants shared with net.rs.
#[allow(dead_code)]
const _TYPES: (u64,) = (SOCK_SEQPACKET,);

/// Convenience: a connected pair of channels dropped into a service-shaped flow — used by
/// tests that emulate a service without the namespace.
#[allow(dead_code)]
pub(crate) fn pair() -> Result<(Channel, Channel)> {
    crate::channel::Channel::create()
}

// Vec import kept for symmetry with the accept loop of more complex servers.
#[allow(dead_code)]
fn _unused(_: Vec<u8>) {}
