//! Owned object handles (closed on drop) and waiting on signals.
//!
//! vibeOS handles are kernel object ids. On Linux there is no such thing, so a handle is an
//! index into a per-process table whose slots describe what backs the object: a file
//! descriptor (files, sockets, channels, pidfds, timerfds) or a memory region (VMOs, which
//! Linux has no fd-less equivalent for). The table is process-local memory, so `fork` carries
//! it into the child with matching fd numbers — handle values survive spawn exactly like they
//! do on vibeOS.

use core::mem::MaybeUninit;

use vibe_abi::{HandleInfo, WaitItem, info, obj, rights, signals};

use crate::error::{Error, Result};
use crate::sync::RawMutex;
use crate::sys;
use crate::time::Instant;

const MAX_HANDLES: usize = 1024;
const INDEX_BITS: u32 = 16;
const INDEX_MASK: u32 = (1 << INDEX_BITS) - 1;

/// What a slot's object is backed by.
#[derive(Clone, Copy)]
pub(crate) enum Backing {
    Free,
    /// A file descriptor. `aux` carries the pid for process handles (the fd is a pidfd).
    Fd { fd: u64, aux: u64 },
    /// Anonymous memory owned by this process (a VMO). Unmapped when the handle closes.
    VmoLocal { ptr: usize, len: usize },
    /// Memory owned by another process (a VMO received over a channel): read through
    /// `process_vm_readv`.
    VmoRemote { pid: u64, addr: u64, len: u64 },
}

#[derive(Clone, Copy)]
pub(crate) struct Slot {
    pub obj_type: u32,
    pub backing: Backing,
    generation: u32,
    /// Rights metadata, tracked exactly like the vibeOS model — duplicates carry a subset,
    /// gaining is INVALID, duplicating without DUPLICATE is ACCESS. Enforcement is
    /// metadata-only (documented port weakening: Linux has no capability objects), but the
    /// introspection semantics the ABI exposes are exact.
    pub rights: u32,
    /// Kernel-object identity shared by duplicates of the same object.
    pub koid: u64,
}

/// Every defined right bit (rights::SECRETS is bit 10).
pub(crate) const ALL_RIGHTS: u32 = (1 << 11) - 1;

/// The rights a fresh object of `obj_type` carries. Resource-only rights (MANAGE,
/// OPEN_PROCESS, NET_ADMIN, SECRETS — bits 7..=10) belong to resource handles alone:
/// a VMO duplicate asking for MANAGE must be INVALID, not silently grantable.
pub(crate) fn full_rights_for(obj_type: u32) -> u32 {
    if obj_type == obj::RESOURCE {
        ALL_RIGHTS
    } else {
        ALL_RIGHTS & !(rights::MANAGE | rights::OPEN_PROCESS | rights::NET_ADMIN | rights::SECRETS)
    }
}

static NEXT_KOID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

fn fresh_koid() -> u64 {
    NEXT_KOID.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

struct Table {
    lock: RawMutex,
    slots: [Slot; MAX_HANDLES],
}

// The table lives in `.data` (not `.bss`) because `Slot` is not zeroable-on-boot in const
// context without a loop; `MAX_HANDLES` small slots are cheap either way.
static mut TABLE_SLOTS: [Slot; MAX_HANDLES] = {
    // Generations start at 1: a zero generation would make the very first handle in slot N
    // encode to the small integer N+1, so raw values like `1` would alias live handles —
    // the ABI requires such values to be invalid (BAD_HANDLE).
    const S: Slot = Slot {
        obj_type: 0,
        backing: Backing::Free,
        generation: 1,
        rights: 0,
        koid: 0,
    };
    [S; MAX_HANDLES]
};

static TABLE_LOCK: RawMutex = RawMutex::new();

fn slots() -> &'static mut [Slot; MAX_HANDLES] {
    // SAFETY: all access happens with TABLE_LOCK held; the table is never moved or aliased
    // outside the lock.
    unsafe { &mut *core::ptr::addr_of_mut!(TABLE_SLOTS) }
}

/// Encodes slot index + generation into a handle value (never 0).
fn encode(index: usize, generation: u32) -> u32 {
    ((generation & 0xffff) << INDEX_BITS) | ((index as u32 + 1) & INDEX_MASK)
}

fn decode(raw: u32) -> Option<(usize, u32)> {
    let idx = (raw & INDEX_MASK) as usize;
    if idx == 0 {
        return None;
    }
    Some((idx - 1, raw >> INDEX_BITS))
}

/// An owned handle; closed when dropped.
#[derive(PartialEq, Eq, Debug)]
pub struct Handle(u32);

impl Handle {
    /// Takes ownership of a raw handle value.
    ///
    /// # Safety
    /// `raw` must be a handle of this process that nothing else will close.
    pub const unsafe fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    pub fn raw(&self) -> u32 {
        self.0
    }

    /// Gives up ownership without closing.
    pub fn into_raw(self) -> u32 {
        let h = self.0;
        core::mem::forget(self);
        h
    }

    /// A new handle to the same object with `rights` (`rights::SAME` keeps them). The
    /// metadata semantics match vibeOS exactly: gaining rights is INVALID, duplicating
    /// without the DUPLICATE right is ACCESS. The backing kernel object is unaffected —
    /// enforcement is metadata-only (documented port weakening).
    pub fn duplicate(&self, want: u32) -> Result<Handle> {
        TABLE_LOCK.lock();
        let r = lookup(self.0).map(|e| (e.obj_type, e.backing, e.rights, e.koid));
        // SAFETY: lock released after copying the small backing descriptor.
        unsafe { TABLE_LOCK.unlock() };
        let (obj_type, backing, have, koid) = r?;
        if have & rights::DUPLICATE == 0 {
            return Err(Error::ACCESS);
        }
        let grant = if want == rights::SAME { have } else { want };
        if grant & !have != 0 {
            return Err(Error::INVALID);
        }
        match backing {
            Backing::Fd { fd, aux } => {
                // dup() shares the open file description, closest to a vibeOS duplicate.
                let nfd = sys::sys(sys::nr::FCNTL, fd, sys::fcntl::F_DUPFD_CLOEXEC, 3, 0, 0, 0)?;
                register_meta(obj_type, Backing::Fd { fd: nfd, aux }, grant, koid)
            }
            Backing::VmoRemote { pid, addr, len } => {
                register_meta(obj_type, Backing::VmoRemote { pid, addr, len }, grant, koid)
            }
            Backing::VmoLocal { ptr, len } => {
                // A duplicate of a local VMO is a non-owning descriptor of the same memory
                // (the original handle owns the mapping; dropping it unmaps). This matches
                // how the compositor will see it after a channel transfer, and carries the
                // shared-memory lifetime caveat documented in vmo.rs.
                register_meta(
                    obj_type,
                    Backing::VmoRemote {
                        pid: crate::start::pid(),
                        addr: ptr as u64,
                        len: len as u64,
                    },
                    grant,
                    koid,
                )
            }
            Backing::Free => Err(Error::BAD_HANDLE),
        }
    }

    pub fn info(&self) -> Result<HandleInfo> {
        object_info(self.0, info::HANDLE)
    }

    /// Blocks until any of `signals` is asserted (or `deadline`); returns the observed signals.
    pub fn wait(&self, signals: u32, deadline: Option<Instant>) -> Result<u32> {
        let mut it = [WaitItem {
            handle: self.0,
            signals,
            ..Default::default()
        }];
        match wait_many(&mut it, deadline) {
            Ok(_) => Ok(it[0].observed),
            Err(e) => Err(e),
        }
    }

    /// Current signals without blocking.
    pub fn signals(&self) -> Result<u32> {
        let mut it = [WaitItem {
            handle: self.0,
            signals: u32::MAX,
            ..Default::default()
        }];
        match wait_many(&mut it, Some(Instant::now())) {
            Ok(_) | Err(Error::TIMED_OUT) => Ok(it[0].observed),
            Err(e) => Err(e),
        }
    }
}

fn lookup(raw: u32) -> Result<&'static Slot> {
    let Some((idx, generation)) = decode(raw) else {
        return Err(Error::BAD_HANDLE);
    };
    let s = slots();
    if idx >= MAX_HANDLES {
        return Err(Error::BAD_HANDLE);
    }
    let slot = &s[idx];
    if slot.generation != generation || matches!(slot.backing, Backing::Free) {
        return Err(Error::BAD_HANDLE);
    }
    // SAFETY: the reference is used only while the lock is held by the caller, or the small
    // Copy fields are read out immediately. Slots are never moved.
    Ok(unsafe { &*(slot as *const Slot) })
}

/// Registers an object in the table, returning its handle. Lock-free callers must hold no
/// lock; the table lock is taken inside.
pub(crate) fn register(obj_type: u32, backing: Backing) -> Result<Handle> {
    register_meta(obj_type, backing, full_rights_for(obj_type), fresh_koid())
}

/// [`register`] with explicit rights/koid metadata (duplicates share the object's koid and
/// carry a rights subset).
pub(crate) fn register_meta(obj_type: u32, backing: Backing, rights: u32, koid: u64) -> Result<Handle> {
    TABLE_LOCK.lock();
    let s = slots();
    let mut out = Err(Error::LIMIT);
    for i in 0..MAX_HANDLES {
        if matches!(s[i].backing, Backing::Free) {
            s[i].obj_type = obj_type;
            s[i].backing = backing;
            s[i].rights = rights;
            s[i].koid = koid;
            out = Ok(Handle(encode(i, s[i].generation)));
            break;
        }
    }
    // SAFETY: insertion complete.
    unsafe { TABLE_LOCK.unlock() };
    out
}

/// Registers an existing raw fd as a handle of its kernel-reported object type —
/// for programs that pass their own std streams on to children.
pub fn register_fd_public(fd: u64) -> Result<Handle> {
    let (ot, _) = backing_of_fd(fd)?;
    register(ot, Backing::Fd { fd, aux: 0 })
}

/// Like [`register_fd_public`] but with an explicit object type (a stand-in for a
/// capability the port models differently, e.g. the root resource).
pub fn register_fd_as(fd: u64, obj_type: u32) -> Result<Handle> {
    register(obj_type, Backing::Fd { fd, aux: 0 })
}

/// The kernel-reported object type of a raw fd.
fn backing_of_fd(fd: u64) -> Result<(u32, Backing)> {
    let ot = crate::sys::fd_obj_type(fd)?;
    Ok((ot, Backing::Fd { fd, aux: 0 }))
}

/// Registers a plain fd of the given object type.
pub(crate) fn register_fd(obj_type: u32, fd: u64) -> Result<Handle> {
    register(obj_type, Backing::Fd { fd, aux: 0 })
}

/// Reads the backing descriptor of a live handle. Returns a copy — the caller uses it
/// unlocked; object lifetimes are managed by `Handle` ownership.
pub(crate) fn backing_of(raw: u32) -> Result<(u32, Backing)> {
    TABLE_LOCK.lock();
    let r = lookup(raw).map(|s| (s.obj_type, s.backing));
    // SAFETY: copy taken under the lock.
    unsafe { TABLE_LOCK.unlock() };
    r
}

/// Whether a raw handle carries every right in `need` — false on any missing right
/// or a dead handle (the non-erroring sibling of [`require_rights`]).
pub(crate) fn has_rights(raw: u32, need: u32) -> bool {
    TABLE_LOCK.lock();
    let r = lookup(raw).map(|s| s.rights);
    // SAFETY: copied under the lock.
    unsafe { TABLE_LOCK.unlock() };
    r.map(|have| have & need == need).unwrap_or(false)
}

/// Validates that a raw handle exists and carries every right in `need` — the enforcement
/// point the raw-syscall shims share (metadata-level, see Slot::rights).
pub(crate) fn require_rights(raw: u32, need: u32) -> Result<()> {
    TABLE_LOCK.lock();
    let r = lookup(raw).map(|s| s.rights);
    // SAFETY: copied under the lock.
    unsafe { TABLE_LOCK.unlock() };
    let have = r?;
    if have & need != need {
        return Err(Error::ACCESS);
    }
    Ok(())
}

/// The fd behind a handle, if fd-backed.
pub fn fd_of(raw: u32) -> Result<u64> {
    match backing_of(raw)? {
        (_, Backing::Fd { fd, .. }) => Ok(fd),
        _ => Err(Error::WRONG_TYPE),
    }
}

/// Process-global cancellation eventfd: closing any handle signals it, waking every
/// blocked `wait_many` so it can re-validate its handles — the port's emulation of the
/// vibeOS kernel's CANCELED-on-close (a Linux ppoll never notices its fds being closed).
static CANCEL_FD: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn cancel_fd() -> u64 {
    let cur = CANCEL_FD.load(core::sync::atomic::Ordering::Acquire);
    if cur != 0 {
        return cur;
    }
    // eventfd2(0, EFD_CLOEXEC|EFD_NONBLOCK) — syscall 290; race losers close their fd.
    match sys::sys(290, 0, 0o4000 | 0o2000000, 0, 0, 0, 0) {
        Ok(fd) => {
            match CANCEL_FD.compare_exchange(0, fd, core::sync::atomic::Ordering::AcqRel, core::sync::atomic::Ordering::Acquire) {
                Ok(_) => fd,
                Err(winner) => {
                    let _ = sys::fd_close(fd);
                    winner
                }
            }
        }
        Err(_) => 0,
    }
}

/// Wakes every wait_many in this process (handle close, see above).
fn signal_cancel() {
    let fd = CANCEL_FD.load(core::sync::atomic::Ordering::Acquire);
    if fd != 0 {
        let _ = sys::fd_write(fd, &1u64.to_ne_bytes());
    }
}

/// True if every handle in `items` is still live (a closed one means CANCELED).
fn all_handles_live(items: &[WaitItem]) -> bool {
    TABLE_LOCK.lock();
    let mut live = true;
    for it in items {
        if lookup(it.handle).is_err() {
            live = false;
            break;
        }
    }
    // SAFETY: result computed under the lock.
    unsafe { TABLE_LOCK.unlock() };
    live
}

/// Releases the slot without closing anything (used when an object is consumed into a
/// wrapper that owns closing itself).
pub(crate) fn release(raw: u32) -> Result<(u32, Backing)> {
    TABLE_LOCK.lock();
    let r = lookup(raw);
    let out = match r {
        Ok(slot) => {
            let idx = decode(raw).unwrap().0;
            let s = slots();
            let b = core::mem::replace(&mut s[idx].backing, Backing::Free);
            let t = s[idx].obj_type;
            s[idx].generation = s[idx].generation.wrapping_add(1);
            Ok((t, b))
        }
        Err(e) => Err(e),
    };
    // SAFETY: slot state consistent again.
    unsafe { TABLE_LOCK.unlock() };
    if out.is_ok() {
        signal_cancel();
    }
    out
}

/// Lifetime ledger for local VMO backing memory. vibeOS object semantics: the
/// pages die when the last handle AND the last mapping are both gone — a mapping
/// alone keeps them alive. The port's borrow mappings point straight into the
/// backing, so the backing may be unmapped only when nothing borrows it.
struct VmoBacking {
    ptr: usize,
    len: usize,
    borrows: usize,
    handle_open: bool,
    /// Live borrow ranges as (offset, len, writable) — the overlap oracle for
    /// protection application (see vmo.rs). Bounded; overflow behaves as overlap.
    ranges: [(usize, usize, bool); 8],
}
static VMO_BACKINGS: crate::sync::Mutex<[Option<VmoBacking>; 32]> = crate::sync::Mutex::new([None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None]);

/// True when the pages may be unmapped now (no open handle, no borrows).
fn backing_releasable(b: &VmoBacking) -> bool {
    !b.handle_open && b.borrows == 0
}

/// Registers a fresh backing at creation (handle open, no borrows).
pub(crate) fn backing_register(ptr: usize, len: usize) {
    let mut t = VMO_BACKINGS.lock();
    if let Some(e) = t.iter_mut().find(|e| e.is_none()) {
        *e = Some(VmoBacking {
            ptr,
            len,
            borrows: 0,
            handle_open: true,
            ranges: [(0, 0, false); 8],
        });
    }
}

/// The last handle closed: unmaps the pages now if nothing borrows them.
fn backing_handle_close(ptr: usize) {
    let mut t = VMO_BACKINGS.lock();
    for e in t.iter_mut() {
        if let Some(b) = e {
            if b.ptr == ptr {
                b.handle_open = false;
                if backing_releasable(b) {
                    let (p, l) = (b.ptr, b.len);
                    *e = None;
                    drop(t);
                    let _ = sys::munmap(p as *mut u8, l);
                }
                return;
            }
        }
    }
}

/// A borrow mapping appeared over the backing at `ptr`.
pub(crate) fn backing_borrow_inc(ptr: usize) {
    backing_borrow_inc_ranged(ptr, 0, 0, false);
}

/// [`backing_borrow_inc`] with the range recorded for the overlap oracle.
pub(crate) fn backing_borrow_inc_ranged(ptr: usize, off: usize, len: usize, writable: bool) {
    let mut t = VMO_BACKINGS.lock();
    for e in t.iter_mut() {
        if let Some(b) = e {
            if b.ptr == ptr {
                b.borrows += 1;
                if len != 0 {
                    if let Some(r) = b.ranges.iter_mut().find(|r| r.1 == 0) {
                        *r = (off, len, writable);
                    }
                }
                return;
            }
        }
    }
}

/// A borrow mapping died: drops its range record too.
pub(crate) fn backing_borrow_dec_ranged(ptr: usize, off: usize) {
    let mut t = VMO_BACKINGS.lock();
    for e in t.iter_mut() {
        if let Some(b) = e {
            if b.ptr == ptr {
                if let Some(r) = b.ranges.iter_mut().find(|r| r.0 == off && r.1 != 0) {
                    *r = (0, 0, false);
                }
                break;
            }
        }
    }
    drop(t);
    backing_borrow_dec(ptr);
}

/// Would pages of a borrow at (off,len,writable) overlap a live borrow of DIFFERENT
/// writability? Then protections cannot be applied honestly (they share the pages).
pub(crate) fn backing_prot_conflicts(ptr: usize, off: usize, len: usize, writable: bool) -> bool {
    let t = VMO_BACKINGS.lock();
    for e in t.iter() {
        if let Some(b) = e {
            if b.ptr == ptr {
                return b.ranges.iter().any(|&(ro, rl, rw)| {
                    rl != 0 && rw != writable && off < ro + rl && ro < off + len
                });
            }
        }
    }
    false
}

/// A borrow mapping died: unmaps the pages when the backing is fully released.
pub(crate) fn backing_borrow_dec(ptr: usize) {
    let mut t = VMO_BACKINGS.lock();
    for e in t.iter_mut() {
        if let Some(b) = e {
            if b.ptr == ptr {
                b.borrows = b.borrows.saturating_sub(1);
                if backing_releasable(b) {
                    let (p, l) = (b.ptr, b.len);
                    *e = None;
                    drop(t);
                    let _ = sys::munmap(p as *mut u8, l);
                }
                return;
            }
        }
    }
}

/// Closes a backing's kernel resources.
fn close_backing(backing: Backing) {
    match backing {
        Backing::Fd { fd, .. } => {
            let _ = sys::fd_close(fd);
        }
        Backing::VmoLocal { ptr, .. } => {
            backing_handle_close(ptr);
        }
        _ => {}
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Ok((_, backing)) = release(self.0) {
            close_backing(backing);
        }
    }
}

/// Fills a `T` info struct for the handle. Only `info::HANDLE` and `info::VMO` are
/// meaningful in userland.
/// The raw-syscall shape of [`object_info`]: writes the info struct for `topic` into
/// `buf`, returns the bytes written. Only the topics the port models are answered.
pub fn object_info_into(h: u32, topic: u32, buf: &mut [u8]) -> Result<usize> {
    // Topic validation precedes everything: an unknown topic is INVALID whoever asks.
    let known = matches!(topic, t if t == info::HANDLE || t == info::PROCESS || t == info::THREAD
        || t == info::VMO || t == info::FILE);
    if !known {
        return Err(Error::INVALID);
    }
    let need = match topic {
        t if t == info::HANDLE => core::mem::size_of::<HandleInfo>(),
        t if t == info::VMO => core::mem::size_of::<vibe_abi::VmoInfo>(),
        t if t == info::PROCESS => core::mem::size_of::<vibe_abi::ProcInfo>(),
        t if t == info::THREAD => core::mem::size_of::<vibe_abi::ThreadInfo>(),
        t if t == info::FILE => core::mem::size_of::<vibe_abi::FileInfo>(),
        _ => 0,
    };
    if buf.len() < need {
        return Err(Error::BUFFER_TOO_SMALL);
    }
    let (obj_type, _backing) = backing_of(h)?;
    match (topic, obj_type) {
        (t, _) if t == info::HANDLE => {
            let hi = object_info::<HandleInfo>(h, topic)?;
            let n = core::mem::size_of::<HandleInfo>().min(buf.len());
            // SAFETY: HandleInfo is plain data; the copy is bounded by both sizes.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    &hi as *const HandleInfo as *const u8,
                    buf.as_mut_ptr(),
                    n,
                );
            }
            Ok(n)
        }
        (t, ot) if t == info::VMO && ot == obj::VMO => {
            let vi = object_info::<vibe_abi::VmoInfo>(h, topic)?;
            let n = core::mem::size_of::<vibe_abi::VmoInfo>().min(buf.len());
            // SAFETY: VmoInfo is plain data; the copy is bounded by both sizes.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    &vi as *const vibe_abi::VmoInfo as *const u8,
                    buf.as_mut_ptr(),
                    n,
                );
            }
            Ok(n)
        }
        (t, ot) if t == info::PROCESS && ot == obj::PROCESS => {
            let pi = object_info::<vibe_abi::ProcInfo>(h, topic)?;
            let n = core::mem::size_of::<vibe_abi::ProcInfo>().min(buf.len());
            // SAFETY: ProcInfo is plain data; the copy is bounded by both sizes.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    &pi as *const vibe_abi::ProcInfo as *const u8,
                    buf.as_mut_ptr(),
                    n,
                );
            }
            Ok(n)
        }
        _ => Err(Error::WRONG_TYPE),
    }
}

pub fn object_info<T: Copy>(h: u32, topic: u32) -> Result<T> {
    let (obj_type, backing) = backing_of(h)?;
    let mut v = MaybeUninit::<T>::uninit();
    let want = core::mem::size_of::<T>();
    match (topic, obj_type) {
        (t, _) if t == info::HANDLE => {
            if want != core::mem::size_of::<HandleInfo>() {
                return Err(Error::INVALID);
            }
            TABLE_LOCK.lock();
            let meta = lookup(h).map(|s| (s.koid, s.rights));
            // SAFETY: copied under the lock.
            unsafe { TABLE_LOCK.unlock() };
            let (koid, rights) = meta?;
            let hi = HandleInfo {
                koid,
                obj_type,
                rights,
            };
            // SAFETY: size checked above; HandleInfo is plain data.
            unsafe { core::ptr::write(v.as_mut_ptr() as *mut HandleInfo, hi) };
        }
        (t, ot) if t == info::VMO && ot == obj::VMO => {
            if want != core::mem::size_of::<vibe_abi::VmoInfo>() {
                return Err(Error::INVALID);
            }
            let (size, committed) = match backing {
                // The Rustux kernel maps anonymous memory EAGERLY (no demand paging —
                // verified in sys_mmap's population loop), so every page of a local VMO is
                // committed from creation. Lazy-commit accounting is impossible here.
                Backing::VmoLocal { len, .. } => (len as u64, len as u64),
                Backing::VmoRemote { len, .. } => (len as u64, len as u64),
                _ => return Err(Error::WRONG_TYPE),
            };
            let vi = vibe_abi::VmoInfo {
                size,
                committed,
                kind: 1,
                _reserved: 0,
            };
            // SAFETY: size checked above; VmoInfo is plain data.
            unsafe { core::ptr::write(v.as_mut_ptr() as *mut vibe_abi::VmoInfo, vi) };
        }
        (t, ot) if t == info::VMO && ot != obj::VMO => return Err(Error::WRONG_TYPE),
        _ => return Err(Error::INVALID),
    }
    // SAFETY: initialised by the matching branch above.
    Ok(unsafe { v.assume_init() })
}

pub(crate) const POLLIN_RAW: u16 = 0x1;
pub(crate) const POLLOUT_RAW: u16 = 0x4;
pub(crate) const POLLERR_RAW: u16 = 0x8;
pub(crate) const POLLHUP_RAW: u16 = 0x10;
pub(crate) const POLLIN: u16 = POLLIN_RAW;
const POLLOUT: u16 = 0x4;
const POLLERR: u16 = 0x8;
const POLLHUP: u16 = 0x10;
const POLLNVAL: u16 = 0x20;

#[repr(C)]
pub(crate) struct PollFd {
    pub(crate) fd: i32,
    pub(crate) events: u16,
    pub(crate) revents: u16,
}

/// A poll event mask for net.rs: 1 = POLLIN, 2 = POLLOUT.
pub(crate) fn poll_events_raw(kind: u32) -> u16 {
    match kind {
        1 => POLLIN_RAW,
        2 => POLLOUT_RAW,
        _ => 0,
    }
}

/// A one-fd poll entry for net.rs's bounded waits.
pub(crate) fn poll_fd_raw(fd: i32, events: u16) -> PollFd {
    PollFd {
        fd,
        events,
        revents: 0,
    }
}

fn poll_events_for(obj_type: u32, sigs: u32) -> u16 {
    // A pidfd signals readability exactly when the process exits — that is TERMINATED, not
    // READABLE. Everything else maps the natural way.
    if obj_type == obj::PROCESS {
        return POLLIN;
    }
    let mut ev = 0;
    if sigs & (signals::READABLE | signals::SIGNALED) != 0 {
        ev |= POLLIN;
    }
    if sigs & signals::WRITABLE != 0 {
        ev |= POLLOUT;
    }
    if sigs & signals::PEER_CLOSED != 0 {
        ev |= POLLIN | POLLHUP;
    }
    ev
}

/// vibeOS `observed` reports every asserted signal, not just the requested ones — the
/// one-shot fill polls the full set (only ever used with a zero timeout, so the
/// level-triggered POLLOUT can't busy-loop a blocking wait).

fn observed_of(obj_type: u32, revents: u16) -> u32 {
    let mut out = 0;
    if revents & POLLNVAL != 0 {
        return signals::PEER_CLOSED;
    }
    if obj_type == obj::PROCESS {
        if revents & POLLIN != 0 {
            out |= signals::TERMINATED;
        }
    } else {
        if revents & POLLIN != 0 {
            out |= signals::READABLE | signals::SIGNALED;
        }
        if revents & POLLOUT != 0 {
            out |= signals::WRITABLE;
        }
    }
    if revents & (POLLHUP | POLLERR) != 0 {
        out |= signals::PEER_CLOSED;
    }
    out
}

/// Blocks until at least one item is satisfied; returns how many are. `observed` is filled in
/// for every item (also on `TIMED_OUT`).
pub fn wait_many(items: &mut [WaitItem], deadline: Option<Instant>) -> Result<usize> {
    if items.len() > 64 {
        return Err(Error::INVALID);
    }
    // Up-front validation, exactly the kernel's order: every handle must exist (BAD_HANDLE),
    // be a waitable object type (WRONG_TYPE — memory objects are not waitable) and carry
    // the WAIT right (ACCESS).
    for it in items.iter() {
        TABLE_LOCK.lock();
        let meta = lookup(it.handle).map(|s| (s.obj_type, s.rights, s.backing));
        // SAFETY: copied under the lock.
        unsafe { TABLE_LOCK.unlock() };
        let (ot, rts, backing) = meta?;
        if matches!(backing, Backing::VmoLocal { .. } | Backing::VmoRemote { .. }) {
            return Err(Error::WRONG_TYPE);
        }
        let _ = ot;
        if rts & rights::WAIT == 0 {
            return Err(Error::ACCESS);
        }
    }
    if items.is_empty() {
        // Pure sleep — no fds to wait on.
        match deadline {
            None => return Err(Error::INVALID),
            Some(d) => {
                crate::time::sleep_until(d);
                return Err(Error::TIMED_OUT);
            }
        }
    }
    // One extra slot: the cancellation eventfd, always polled as index nfds (not mapped
    // to any item).
    let mut fds: [MaybeUninit<PollFd>; 65] = [const { MaybeUninit::uninit() }; 65];
    let mut map: [usize; 64] = [0; 64]; // pollfd index -> item index
    let mut obj_types: [u32; 64] = [0; 64];
    let mut nfds = 0usize;
    let mut err = None;
    for (i, it) in items.iter_mut().enumerate() {
        if i >= 64 {
            break;
        }
        it.observed = 0;
        match fd_of(it.handle) {
            Ok(fd) => {
                let (ot, _) = backing_of(it.handle).unwrap_or((0, Backing::Free));
                fds[nfds].write(PollFd {
                    fd: fd as i32,
                    events: poll_events_for(ot, it.signals),
                    revents: 0,
                });
                obj_types[nfds] = ot;
                map[nfds] = i;
                nfds += 1;
            }
            Err(e) => {
                // Non-fd handles can't be waited on; remember but keep polling the rest.
                if err.is_none() {
                    err = Some(e);
                }
            }
        }
    }
    if nfds == 0 {
        return Err(err.unwrap_or(Error::BAD_HANDLE));
    }
    let cfd = cancel_fd();
    fds[nfds].write(PollFd {
        fd: cfd as i32,
        events: POLLIN,
        revents: 0,
    });
    let total = nfds + 1;
    // The wait loops: a cancel-fd wakeup with all handles still live is spurious (an
    // unrelated close), and the wait re-enters with the remaining time recomputed.
    loop {
    let timeout = match deadline {
        None => -1i64,
        Some(d) => {
            let now = Instant::now().as_nanos();
            let rel = d.as_nanos().saturating_sub(now);
            // ppoll takes a timespec; approximate in ms for the poll(2) fallback path — we
            // use ppoll so compute the timespec below instead.
            rel as i64
        }
    };
    let mut ts = sys::Timespec { sec: 0, nsec: 0 };
    let tsp = if timeout < 0 {
        0
    } else {
        ts.sec = (timeout as u64 / 1_000_000_000) as i64;
        ts.nsec = (timeout as u64 % 1_000_000_000) as i64;
        &ts as *const sys::Timespec as u64
    };
    // Re-arm revents for the re-entered poll.
    for p in 0..total {
        unsafe { (*(fds[p].as_mut_ptr())).revents = 0 };
    }
    let r = sys::sys_no_retry(
        sys::nr::PPOLL,
        fds.as_mut_ptr() as u64,
        total as u64,
        tsp,
        0,
        8,
        0,
    );
    // Cancellation: a waited-on handle was closed underneath us. Drain the eventfd (the
    // counter is shared process-wide; draining is best-effort) and report CANCELED.
    // SAFETY: entries 0..total were initialised above.
    let cancel_hit = unsafe { fds[nfds].as_ptr().read() }.revents & POLLIN != 0;
    if cancel_hit {
        let mut sink = [0u8; 8];
        let _ = sys::fd_read(cfd, &mut sink);
        if !all_handles_live(items) {
            return Err(Error::CANCELED);
        }
    }
    // Copy revents out — fds array is MaybeUninit but the first nfds entries are ours.
    let mut satisfied = 0usize;
    let timed_out = match r {
        Ok(0) => true,
        Ok(_) => false,
        Err(Error::TIMED_OUT) => true,
        Err(Error::CANCELED) => return Ok(0), // EINTR: spurious wakeup, callers re-wait
        Err(e) => return Err(e),
    };
    for p in 0..nfds {
        // SAFETY: entries 0..nfds were initialised above and ppoll wrote revents.
        let pf = unsafe { fds[p].as_ptr().read() };
        let item = map[p];
        let mut obs = if pf.revents == 0 {
            0
        } else {
            observed_of(obj_types[p], pf.revents)
        };
        // PRESENT_DONE is a level-triggered vibeOS kernel signal with no poll(2) twin: on
        // this port presents are synchronous pwrite copies, so the signal is asserted
        // whenever anyone asks — exactly like the kernel's "no present in flight" state.
        if obj_types[p] == obj::DISPLAY && items[item].signals & signals::PRESENT_DONE != 0 {
            obs |= signals::PRESENT_DONE;
        }
        if obs == 0 {
            continue;
        }
        items[item].observed |= obs;
        if obs & items[item].signals != 0 {
            satisfied += 1;
        }
    }
    if timed_out && satisfied == 0 {
        // vibeOS fills `observed` even when the wait times out — poll once more with a zero
        // timeout so the items carry the objects' current signal state.
        let mut tsz = sys::Timespec { sec: 0, nsec: 0 };
        for p in 0..total {
            unsafe {
                (*(fds[p].as_mut_ptr())).revents = 0;
                if p < nfds {
                    (*(fds[p].as_mut_ptr())).events = POLLIN | POLLOUT | POLLHUP;
                }
            };
        }
        let _ = sys::sys_no_retry(
            sys::nr::PPOLL,
            fds.as_mut_ptr() as u64,
            total as u64,
            &mut tsz as *mut sys::Timespec as u64,
            0,
            8,
            0,
        );
        for p in 0..nfds {
            // SAFETY: entries 0..nfds were initialised above.
            let pf = unsafe { fds[p].as_ptr().read() };
            if pf.revents != 0 {
                items[map[p]].observed |= observed_of(obj_types[p], pf.revents);
            }
        }
        return Err(Error::TIMED_OUT);
    }
    if satisfied == 0 {
        // Spurious wakeup (EINTR or an unrelated close): re-enter the poll unless the
        // deadline has passed.
        if let Some(d) = deadline {
            if Instant::now().as_nanos() >= d.as_nanos() {
                return Err(Error::TIMED_OUT);
            }
        }
        continue;
    }
    return Ok(satisfied);
    }
}

/// Implemented by typed handle wrappers.
pub trait AsHandle {
    fn as_handle(&self) -> &Handle;
    fn raw(&self) -> u32 {
        self.as_handle().raw()
    }
}

impl AsHandle for Handle {
    fn as_handle(&self) -> &Handle {
        self
    }
}

/// A wait item for `h` (helper for [`wait_many`]).
pub fn wait_item(h: &impl AsHandle, signals: u32) -> WaitItem {
    WaitItem {
        handle: h.raw(),
        signals,
        ..Default::default()
    }
}
