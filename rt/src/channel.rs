//! Channels: message pipes carrying bytes and handles.
//!
//! A vibeOS channel is a kernel object; here it is an `AF_UNIX`/`SOCK_SEQPACKET` socketpair —
//! seqpacket preserves message boundaries, which is the channel model. Handles travel two
//! ways: fd-backed objects as real file descriptors in a `SCM_RIGHTS` control message, and
//! VMOs as memory descriptors `(pid, addr, len)` inside the message bytes (Linux has no
//! fd-less shareable memory object; see `crate::vmo`). The envelope is added and stripped
//! here, so `vibe-proto` and every application see exactly the vibeOS channel semantics.

use alloc::vec::Vec;

use vibe_abi::{limits, obj, signals};

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle, backing_of};
use crate::msg::{Decoder, Encoder, Message};
use crate::sys;
use crate::time::Instant;

const AF_UNIX: u64 = 1;
const SOCK_STREAM: u64 = 1;
const SOCK_SEQPACKET: u64 = 5;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_CMSG_CLOEXEC: u64 = 0x40000000;
const SCM_RIGHTS: u32 = 1;
const SOL_SOCKET: u32 = 1;

const WIRE_MAGIC: u32 = 0x564d_5347; // "VMSG"
const KIND_FD: u32 = 1;
const KIND_VMO: u32 = 2;

/// Wire header: magic, payload bytes, handle count.
const HDR_LEN: usize = 12;
/// Per-handle wire descriptor: kind, obj_type, aux0..aux2.
const DESC_LEN: usize = 4 + 4 + 8 * 3;
/// Kernel seqpacket records cap at UNIX_BUF-2 = 4094 framed bytes and the whole
/// ring is only 4096, so large wire messages are fragmented: the first record
/// carries the envelope header, descriptors and passed fds, continuations carry
/// pure payload. 2048 keeps two records in flight in the tiny ring. Weakening:
/// fragmentation is not atomic across concurrent writers to one end (in practice
/// each end has a single writer — pipes, accepted service sockets).
// Two different kernel caps shape the wire: plain write/sendto frame one
// seqpacket record per call capped at UNIX_BUF-2 = 4094 payload bytes, but the
// kernel's sendmsg path stages the payload in a 1024-byte stack buffer first
// (EMSGSIZE past it) — so records carrying fds (sendmsg-only) cap at 1024.
// 2048 rather than the cap itself: the ring is only 4096 total, and a record
// above half of it cannot fit until the ring drains completely, which
// serialises writer and reader; smaller records pipeline.
const RECORD_CAP: usize = 2048;
const SENDMSG_CAP: usize = 1024;

/// Most bytes a wire message can take.
const WIRE_MAX: usize = HDR_LEN + DESC_LEN * limits::MSG_HANDLES_MAX + limits::MSG_BYTES_MAX;

/// One endpoint of a channel.
#[derive(Debug)]
pub struct Channel(Handle);

#[repr(C)]
pub(crate) struct IOVec {
    pub(crate) base: u64,
    pub(crate) len: u64,
}

#[repr(C)]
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

/// The kernel's ucred for SO_PEERCRED.
#[repr(C)]
struct UCred {
    pid: i32,
    uid: u32,
    gid: u32,
}

/// The pid of the channel peer. VMO memory descriptors must name memory owned by the
/// process at the other end — anything else is a confused-deputy read of a third process's
/// memory through this one (`process_vm_readv` authorizes against the target, not the
/// sender's relationship to it).
fn peer_pid(fd: u64) -> Result<u64> {
    let mut cred = UCred { pid: 0, uid: 0, gid: 0 };
    let mut len = core::mem::size_of::<UCred>() as u32;
    sys::getsockopt(
        fd,
        SOL_SOCKET as u64,
        17, // SO_PEERCRED
        &mut cred as *mut UCred as u64,
        &mut len as *mut u32 as u64,
    )?;
    Ok(cred.pid as u64)
}

/// Waits until the channel is writable or the peer closes — used mid-message, where
/// SHOULD_WAIT can no longer surface (bytes are already committed to the pipe).
fn wait_writable(h: u32) -> Result<()> {
    let mut it = [vibe_abi::WaitItem {
        handle: h,
        signals: signals::WRITABLE | signals::PEER_CLOSED,
        ..Default::default()
    }];
    crate::handle::wait_many(&mut it, None)?;
    if it[0].observed & signals::PEER_CLOSED != 0 {
        return Err(Error::PEER_CLOSED);
    }
    Ok(())
}

/// Waits until the channel is readable or the peer closes — used mid-message, where
/// SHOULD_WAIT can no longer surface (bytes of a partial message are already consumed).
fn wait_readable(h: u32) -> Result<()> {
    let mut it = [vibe_abi::WaitItem {
        handle: h,
        signals: signals::READABLE | signals::PEER_CLOSED,
        ..Default::default()
    }];
    crate::handle::wait_many(&mut it, None)?;
    if it[0].observed & signals::PEER_CLOSED != 0 {
        return Err(Error::PEER_CLOSED);
    }
    Ok(())
}

fn send_with_fds(fd: u64, data: &[u8], fds: &[u64]) -> Result<()> {
    send_with_fds_fl(fd, data, fds, MSG_DONTWAIT)
}

fn send_with_fds_fl(fd: u64, data: &[u8], fds: &[u64], flags: u64) -> Result<()> {
    let iov = IOVec {
        base: data.as_ptr() as u64,
        len: data.len() as u64,
    };
    // Control buffer: one cmsghdr (16 bytes) + up to 16 fds, aligned for the header word.
    #[repr(align(8))]
    struct CBuf([u8; 16 + 4 * limits::MSG_HANDLES_MAX + 8]);
    let mut cbuf = CBuf([0u8; 16 + 4 * limits::MSG_HANDLES_MAX + 8]);
    let cbuf = &mut cbuf.0;
    let controllen = if fds.is_empty() { 0 } else { 16 + 4 * fds.len() };
    let mut msg = MsgHdr {
        name: 0,
        namelen: 0,
        _pad: 0,
        iov: &iov as *const IOVec as u64,
        iovlen: 1,
        control: if fds.is_empty() { 0 } else { cbuf.as_mut_ptr() as u64 },
        controllen: controllen as u64,
        flags: 0,
        _pad2: 0,
    };
    if !fds.is_empty() {
        // SAFETY: cbuf layout — cmsg_len (u64), cmsg_level (u32), cmsg_type (u32), then the
        // fd array. All writes stay inside cbuf.
        unsafe {
            let p = cbuf.as_mut_ptr();
            (p as *mut u64).write(controllen as u64);
            (p.add(8) as *mut u32).write(SOL_SOCKET);
            (p.add(12) as *mut u32).write(SCM_RIGHTS);
            let fdarr = p.add(16) as *mut u32;
            for (i, &f) in fds.iter().enumerate() {
                fdarr.add(i).write(f as u32);
            }
        }
    }
    let r = sys::sendmsg(fd, &mut msg as *mut MsgHdr as u64, flags);
    match r {
        Ok(_) => Ok(()),
        Err(Error::PEER_CLOSED) => Err(Error::PEER_CLOSED),
        Err(e) => Err(e),
    }
}

/// Sends one byte-only record framed by the kernel's seqpacket write path —
/// sendto with no destination and MSG_DONTWAIT, which bypasses the sendmsg
/// staging buffer (1024 bytes) and caps at the ring's 4094 instead.
fn send_bytes_record(fd: u64, data: &[u8]) -> Result<()> {
    sys::sendto(fd, data.as_ptr() as u64, data.len() as u64, MSG_DONTWAIT, 0, 0).map(|_| ())
}

/// Blocking-flavoured variant for mid-message continuations, where SHOULD_WAIT
/// can no longer surface. Neither blocking primitive is reliable on this
/// kernel: ppoll writability waits are never re-evaluated (wake_pollers is not
/// wired into the unix paths) and the native UnixSend block livelocks — so the
/// wait is timeout-driven: a short sleep, then retry. Worst case a millisecond
/// of latency per ring roundtrip, no dependence on kernel wakeups at all.
fn send_bytes_record_blocking(fd: u64, data: &[u8]) -> Result<()> {
    let mut spins = 0u32;
    loop {
        match sys::sendto(fd, data.as_ptr() as u64, data.len() as u64, MSG_DONTWAIT, 0, 0) {
            Err(Error::SHOULD_WAIT) => {
                spins += 1;
                if spins % 4096 == 2048 {
                    let _ = sys::fd_write(2, b"WSTUCK\n");
                }
                sys::nanosleep(1_000_000);
            }
            r => return r.map(|_| ()),
        }
    }
}

/// Blocking sendmsg variant — same kernel-wakeup reasoning as
/// send_bytes_record_blocking: the native UnixSend wait is woken on drain,
/// a ppoll writability wait never is.
fn send_with_fds_blocking(fd: u64, data: &[u8], fds: &[u64]) -> Result<()> {
    loop {
        match send_with_fds_fl(fd, data, fds, MSG_DONTWAIT) {
            Err(Error::SHOULD_WAIT) => sys::nanosleep(1_000_000),
            r => return r,
        }
    }
}

/// Receives one message. Returns (payload_len, fds, truncated_or_bad).
fn recv_with_fds(fd: u64, buf: &mut [u8]) -> Result<(usize, Vec<u64>)> {
    recv_with_fds_fl(fd, buf, MSG_DONTWAIT)
}

/// Blocking variant for mid-message continuation records, where SHOULD_WAIT
/// can no longer surface. Same kernel-wakeup reasoning as
/// send_bytes_record_blocking: native UnixRecvM waits are woken by the peer's
/// send, ppoll waiters are not re-evaluated on this kernel.
fn recv_with_fds_blocking(fd: u64, buf: &mut [u8]) -> Result<(usize, Vec<u64>)> {
    let mut spins = 0u32;
    loop {
        match recv_with_fds_fl(fd, buf, MSG_DONTWAIT) {
            Err(Error::SHOULD_WAIT) => {
                spins += 1;
                if spins % 4096 == 2048 {
                    let _ = sys::fd_write(2, b"RSTUCK\n");
                }
                sys::nanosleep(1_000_000);
            }
            r => return r,
        }
    }
}

fn recv_with_fds_fl(fd: u64, buf: &mut [u8], flags: u64) -> Result<(usize, Vec<u64>)> {
    let mut iov = IOVec {
        base: buf.as_mut_ptr() as u64,
        len: buf.len() as u64,
    };
    #[repr(align(8))]
    struct CBuf([u8; 16 + 4 * limits::MSG_HANDLES_MAX + 8]);
    let mut cbuf = CBuf([0u8; 16 + 4 * limits::MSG_HANDLES_MAX + 8]);
    let cbuf = &mut cbuf.0;
    let mut msg = MsgHdr {
        name: 0,
        namelen: 0,
        _pad: 0,
        iov: &mut iov as *mut IOVec as u64,
        iovlen: 1,
        control: cbuf.as_mut_ptr() as u64,
        controllen: cbuf.len() as u64,
        flags: 0,
        _pad2: 0,
    };
    let n = sys::recvmsg(fd, &mut msg as *mut MsgHdr as u64, flags | MSG_CMSG_CLOEXEC)?;
    if n == 0 {
        return Err(Error::PEER_CLOSED);
    }
    let mut fds = Vec::new();
    if msg.controllen >= 16 {
        // SAFETY: the kernel wrote a cmsghdr chain inside cbuf.
        unsafe {
            let p = cbuf.as_ptr();
            let cmsg_len = (p as *const u64).read() as usize;
            let level = (p.add(8) as *const u32).read();
            let typ = (p.add(12) as *const u32).read();
            if level == SOL_SOCKET && typ == SCM_RIGHTS && cmsg_len >= 16 {
                let nfd = (cmsg_len - 16) / 4;
                let fdarr = p.add(16) as *const u32;
                for i in 0..nfd.min(limits::MSG_HANDLES_MAX) {
                    fds.push(fdarr.add(i).read() as u64);
                }
            }
        }
    }
    Ok((n as usize, fds))
}

impl Channel {
    /// A connected pair.
    pub fn create() -> Result<(Channel, Channel)> {
        let mut fds = [0u64; 2];
        let mut raw = [0i32; 2];
        sys::socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, raw.as_mut_ptr() as u64)?;
        fds[0] = raw[0] as u64;
        fds[1] = raw[1] as u64;
        let a = crate::handle::register(obj::CHANNEL, Backing::Fd { fd: fds[0], aux: 0 })?;
        let b = crate::handle::register(obj::CHANNEL, Backing::Fd { fd: fds[1], aux: 0 })?;
        record_pair(a.raw(), b.raw());
        Ok((Channel(a), Channel(b)))
    }

    /// A connected pair on a BYTE-STREAM conn (SOCK_STREAM unix socketpair):
    /// reads split and merge sends freely — POSIX pipe semantics for children
    /// that `read()` in any chunk size (on SOCK_SEQPACKET a short read drops
    /// the record's surplus — a glibc program that reads byte-wise, like
    /// bash's `read(0, _, 1)`, gets the first byte of every record and loses
    /// the rest). Envelope reads/writes still work — reassembly counts bytes,
    /// not records — but messages are no longer atomic across writers.
    pub fn create_stream() -> Result<(Channel, Channel)> {
        let mut raw = [0i32; 2];
        sys::socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, raw.as_mut_ptr() as u64)?;
        let a = crate::handle::register(obj::CHANNEL, Backing::Fd { fd: raw[0] as u64, aux: 0 })?;
        let b = crate::handle::register(obj::CHANNEL, Backing::Fd { fd: raw[1] as u64, aux: 0 })?;
        record_pair(a.raw(), b.raw());
        Ok((Channel(a), Channel(b)))
    }

    pub fn from_handle(h: Handle) -> Self {
        Channel(h)
    }

    /// The peer endpoint raw value recorded at `create`, if both ends still live in this
    /// process. Stale entries die with the generation check inside the handle lookup.
    pub fn peer_of(raw: u32) -> Option<u32> {
        peer_of_impl(raw)
    }

    pub fn into_handle(self) -> Handle {
        self.0
    }

    /// Queues a message. On success the handles are moved (the vector is emptied); on error
    /// they stay in `handles` so the caller can retry.
    pub fn write(&self, data: &[u8], handles: &mut Vec<Handle>) -> Result<()> {
        Self::write_raw(self.0.raw(), data, handles)
    }

    pub(crate) fn write_raw(h: u32, data: &[u8], handles: &mut Vec<Handle>) -> Result<()> {
        Self::write_raw_mode(h, data, handles, false)
    }

    /// `blocking`: even the first record waits inside the kernel rather than
    /// surfacing SHOULD_WAIT — for callers that accept blocking semantics
    /// (`write_blocking`, stream writes), because ppoll writability waits are
    /// never re-evaluated on this kernel (see send_bytes_record_blocking).
    pub(crate) fn write_raw_mode(
        h: u32,
        data: &[u8],
        handles: &mut Vec<Handle>,
        blocking: bool,
    ) -> Result<()> {
        if data.len() > limits::MSG_BYTES_MAX || handles.len() > limits::MSG_HANDLES_MAX {
            return Err(Error::TOO_BIG);
        }
        let fd = crate::handle::fd_of(h)?;
        // Build the wire envelope.
        let mut wire: Vec<u8> = Vec::with_capacity(HDR_LEN + handles.len() * DESC_LEN + data.len());
        let mut fds: Vec<u64> = Vec::new();
        let mut descs: Vec<u8> = Vec::new();
        for hh in handles.iter() {
            let (obj_type, backing) = backing_of(hh.raw())?;
            let (kind, a0, a1, a2) = match backing {
                Backing::Fd { fd: hfd, aux } => {
                    fds.push(hfd);
                    (KIND_FD, aux, 0, 0)
                }
                Backing::VmoLocal { ptr, len } => {
                    (KIND_VMO, ptr as u64, len as u64, crate::start::pid())
                }
                Backing::VmoRemote { pid, addr, len } => (KIND_VMO, addr, len, pid),
                Backing::Free => return Err(Error::BAD_HANDLE),
            };
            descs.extend_from_slice(&kind.to_le_bytes());
            descs.extend_from_slice(&obj_type.to_le_bytes());
            descs.extend_from_slice(&a0.to_le_bytes());
            descs.extend_from_slice(&a1.to_le_bytes());
            descs.extend_from_slice(&a2.to_le_bytes());
        }
        wire.extend_from_slice(&WIRE_MAGIC.to_le_bytes());
        wire.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wire.extend_from_slice(&(handles.len() as u32).to_le_bytes());
        wire.extend_from_slice(&descs);
        wire.extend_from_slice(data);
        // The first record carries the fds (so it must go through sendmsg and
        // fit the kernel's 1024-byte staging when fds ride along); continuation
        // records carry bytes only and use sendto, capped by the ring framing.
        let first_cap = if fds.is_empty() { RECORD_CAP } else { SENDMSG_CAP };
        if wire.len() <= first_cap {
            if fds.is_empty() {
                // No handles: sendto avoids the sendmsg staging cap entirely.
                if blocking {
                    send_bytes_record_blocking(fd, &wire)?;
                } else {
                    send_bytes_record(fd, &wire)?;
                }
            } else if blocking {
                send_with_fds_blocking(fd, &wire, &fds)?;
            } else {
                send_with_fds(fd, &wire, &fds)?;
            }
        } else {
            // Fragmented send — see RECORD_CAP. A SHOULD_WAIT on the first
            // record means nothing was committed and propagates, so the
            // caller's retry restarts cleanly. Mid-message waits are internal:
            // surfacing SHOULD_WAIT would restart the whole message and corrupt.
            let first_send = if fds.is_empty() {
                if blocking {
                    send_bytes_record_blocking(fd, &wire[..first_cap])
                } else {
                    send_bytes_record(fd, &wire[..first_cap])
                }
            } else if blocking {
                send_with_fds_blocking(fd, &wire[..first_cap], &fds)
            } else {
                send_with_fds(fd, &wire[..first_cap], &fds)
            };
            match first_send {
                Err(Error::SHOULD_WAIT) => return Err(Error::SHOULD_WAIT),
                r => r?,
            }
            let mut done = first_cap;
            while done < wire.len() {
                let end = (done + RECORD_CAP).min(wire.len());
                send_bytes_record_blocking(fd, &wire[done..end])?;
                done = end;
            }
        }
        for h in handles.drain(..) {
            // Now owned by the message.
            let _ = h.into_raw();
        }
        Ok(())
    }

    /// Writes, waiting while the peer's queue is full. Fully blocking end to
    /// end: kernel-native waits wake on this kernel, ppoll writability waits
    /// do not (see send_bytes_record_blocking).
    pub fn write_blocking(&self, data: &[u8], handles: &mut Vec<Handle>) -> Result<()> {
        Self::write_raw_mode(self.0.raw(), data, handles, true)
    }

    /// Non-blocking read into `buf` (resized to the message) and `handles` (replaced).
    /// `SHOULD_WAIT` if empty, `PEER_CLOSED` if empty and the peer is gone.
    pub fn read(&self, buf: &mut Vec<u8>, handles: &mut Vec<Handle>) -> Result<()> {
        Self::read_raw(self.0.raw(), buf, handles)
    }

    /// The raw vibeOS `channel_read` shape: bounded byte/handle arrays and a ReadResult.
    pub(crate) fn channel_read_raw(
        h: u32,
        bytes: &mut [u8],
        handles: &mut [u32],
        actual: &mut vibe_abi::ReadResult,
    ) -> Result<()> {
        let mut buf = alloc::vec::Vec::new();
        let mut hs: Vec<Handle> = alloc::vec::Vec::new();
        Self::read_raw(h, &mut buf, &mut hs)?;
        let n = buf.len().min(bytes.len());
        bytes[..n].copy_from_slice(&buf[..n]);
        let hn = hs.len().min(handles.len());
        for (d, s) in handles[..hn].iter_mut().zip(&hs) {
            *d = s.raw();
        }
        // The unread remainder is dropped (vibeOS semantics: one message per read; the
        // caller sized its arrays). Received handles the caller could not take are closed.
        for h in hs.into_iter().skip(hn) {
            drop(h);
        }
        actual.bytes = n as u32;
        actual.handles = hn as u32;
        Ok(())
    }

    pub(crate) fn read_raw(h: u32, buf: &mut Vec<u8>, handles: &mut Vec<Handle>) -> Result<()> {
        let fd = crate::handle::fd_of(h)?;
        // The scratch must never be smaller than a record: seqpacket reads discard
        // the surplus past the buffer silently. Writers fragment at RECORD_CAP.
        let mut scratch = [0u8; 4096];
        let (n, fds) = recv_with_fds(fd, &mut scratch)?;
        let magic_ok = n >= HDR_LEN && u32::from_le_bytes(scratch[0..4].try_into().unwrap()) == WIRE_MAGIC;
        if !magic_ok {
            // A record without our envelope is a foreign writer's payload: a spawned
            // program's fd1 is this same socket, and its plain write() frames bare
            // records. They ARE the message bytes — a byte-stream read must not
            // error on them (an Err(IO) here latches output_closed upstream and
            // deafens the channel forever). Any fds that smuggled in are closed:
            // only an envelope may carry handles.
            for f in fds {
                let _ = sys::fd_close(f);
            }
            handles.clear();
            buf.clear();
            buf.extend_from_slice(&scratch[..n]);
            return Ok(());
        }
        let payload_len = u32::from_le_bytes(scratch[4..8].try_into().unwrap()) as usize;
        let nh = u32::from_le_bytes(scratch[8..12].try_into().unwrap()) as usize;
        if nh > limits::MSG_HANDLES_MAX || payload_len > WIRE_MAX {
            return Err(Error::IO);
        }
        let desc_end = HDR_LEN + nh * DESC_LEN;
        if desc_end > n {
            // Our writer always puts the whole header block in the first record;
            // anything else is a corrupt or foreign peer.
            return Err(Error::IO);
        }
        // The header block must outlive the reassembly: continuation receives
        // reuse `scratch`, so copy it aside. Bounded: HDR + MSG_HANDLES_MAX descs.
        let mut hdr = [0u8; HDR_LEN + DESC_LEN * limits::MSG_HANDLES_MAX];
        hdr[..desc_end].copy_from_slice(&scratch[..desc_end]);
        // Reassemble the payload across continuation records (see RECORD_CAP).
        buf.clear();
        buf.extend_from_slice(&scratch[desc_end..n]);
        while buf.len() < payload_len {
            // Mid-message: cannot surface SHOULD_WAIT (bytes already consumed)
            // — the continuation reads block in the kernel (see
            // recv_with_fds_blocking: ppoll is never re-evaluated on drain).
            let m = match recv_with_fds_blocking(fd, &mut scratch) {
                Ok((m, extra)) => {
                    // Continuations carry no handles; close any a hostile peer sent.
                    for f in extra {
                        let _ = sys::fd_close(f);
                    }
                    m
                }
                Err(e) => {
                    buf.clear();
                    return Err(e);
                }
            };
            buf.extend_from_slice(&scratch[..m]);
        }
        if buf.len() > payload_len {
            buf.truncate(payload_len);
        }
        // Parse descriptors — from the saved header block of the first record;
        // `buf` is already the reassembled payload.
        let first = &hdr[..];
        handles.clear();
        let mut fd_idx = 0usize;
        let mut ok = true;
        let mut need_peer_check = false;
        for i in 0..nh {
            let base = HDR_LEN + i * DESC_LEN;
            let kind = u32::from_le_bytes(first[base..base + 4].try_into().unwrap());
            let obj_type = u32::from_le_bytes(first[base + 4..base + 8].try_into().unwrap());
            let a0 = u64::from_le_bytes(first[base + 8..base + 16].try_into().unwrap());
            let a1 = u64::from_le_bytes(first[base + 16..base + 24].try_into().unwrap());
            let a2 = u64::from_le_bytes(first[base + 24..base + 32].try_into().unwrap());
            let backing = match kind {
                KIND_FD => {
                    if fd_idx >= fds.len() {
                        ok = false;
                        break;
                    }
                    let f = fds[fd_idx];
                    fd_idx += 1;
                    Backing::Fd { fd: f, aux: a0 }
                }
                KIND_VMO => {
                    // The descriptor's pid/addr/len are fully sender-controlled; the pid
                    // must be the peer's own, checked against the kernel's credentials
                    // below — otherwise the peer could name a third process whose memory
                    // this process can read, a confused-deputy disclosure.
                    need_peer_check = true;
                    Backing::VmoRemote {
                        pid: a2,
                        addr: a0,
                        len: a1,
                    }
                }
                _ => {
                    ok = false;
                    break;
                }
            };
            match crate::handle::register(obj_type, backing) {
                Ok(hh) => handles.push(hh),
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        // Every received fd a descriptor did not consume is closed here — otherwise a
        // peer could leak this process's fd table empty by attaching extras.
        for &f in fds.iter().skip(fd_idx) {
            let _ = sys::fd_close(f);
        }
        if ok && need_peer_check {
            match peer_pid(fd) {
                Ok(pp) => {
                    for h in handles.iter() {
                        if let Ok((_, Backing::VmoRemote { pid, .. })) = backing_of(h.raw()) {
                            if pid != pp {
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                Err(_) => ok = false,
            }
        }
        if !ok {
            handles.clear();
            buf.clear();
            return Err(Error::IO);
        }
        Ok(())
    }

    /// Blocking read (until a message arrives, the peer closes, or `deadline`).
    pub fn recv(
        &self,
        buf: &mut Vec<u8>,
        handles: &mut Vec<Handle>,
        deadline: Option<Instant>,
    ) -> Result<()> {
        loop {
            match self.read(buf, handles) {
                Err(Error::SHOULD_WAIT) => {
                    self.0
                        .wait(signals::READABLE | signals::PEER_CLOSED, deadline)?;
                }
                r => return r,
            }
        }
    }

    /// Encodes and sends a typed message.
    pub fn send<M: Message>(&self, m: &M) -> Result<()> {
        let mut e = Encoder::new();
        m.encode(&mut e);
        let (data, mut handles) = e.finish();
        self.write_blocking(&data, &mut handles)
    }

    /// Receives and decodes a typed message (blocking).
    pub fn receive<M: Message>(&self, deadline: Option<Instant>) -> Result<M> {
        let mut buf = Vec::new();
        let mut handles = Vec::new();
        self.recv(&mut buf, &mut handles, deadline)?;
        let mut d = Decoder::new(&buf, handles);
        M::decode(&mut d)
    }
}

impl AsHandle for Channel {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}

// ---- endpoint pairing (the channel_write self/peer transfer rule) ----

static PAIR_LOCK: crate::sync::RawMutex = crate::sync::RawMutex::new();
static mut PAIRS: [(u32, u32); 64] = [(0, 0); 64];

fn record_pair(a: u32, b: u32) {
    PAIR_LOCK.lock();
    // SAFETY: single-threaded under the lock; the table is small and append-only,
    // reusing zeroed or dead slots.
    unsafe {
        let tbl = &mut *core::ptr::addr_of_mut!(PAIRS);
        for e in tbl.iter_mut() {
            let dead = e.0 == 0
                || crate::handle::backing_of(e.0).is_err()
                || crate::handle::backing_of(e.1).is_err();
            if dead {
                *e = (a, b);
                break;
            }
        }
        crate::sync::RawMutex::unlock(&PAIR_LOCK);
    }
}

fn peer_of_impl(raw: u32) -> Option<u32> {
    PAIR_LOCK.lock();
    // SAFETY: read under the lock.
    let out = unsafe {
        let tbl = &*core::ptr::addr_of!(PAIRS);
        let mut r = None;
        for &(x, y) in tbl.iter() {
            if x == raw {
                r = Some(y);
            } else if y == raw {
                r = Some(x);
            }
        }
        crate::sync::RawMutex::unlock(&PAIR_LOCK);
        r
    };
    out
}
