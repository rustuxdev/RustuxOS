//! The protected secret store (`vibe_abi::sys::SECRET_*`) and buffers for secret bytes.
//!
//! The store is a directory on the data volume that no path-taking call reaches; a program
//! needs a resource handle with `rights::SECRETS`. The launcher gives one, through the
//! terminal, to the Agent entry only (`apps.conf` capability `secrets`).
//!
//! * [`SecretKeeper`]: the capability, reduced to exactly `SECRETS` on receipt (no
//!   `TRANSFER`, no `DUPLICATE`: the kernel refuses to pass it to a child, even by mistake).
//! * [`take_for_launch`]: for a launcher in between (the terminal): takes the startup
//!   handle that carries exactly the capability, to move it on to the one program it starts.
//! * [`SecretBuf`]: bytes erased (the whole allocation) when dropped, never printed by
//!   `Debug`.

use alloc::vec::Vec;
use core::fmt;

use vibe_abi::{limits, rights};
use vibe_crypto::zeroize::Zeroize;

use crate::error::{Error, Result};
use crate::handle::Handle;

/// The rights of the handle a launcher passes on: what the compositor grants (`BASIC |
/// SECRETS`), so it can be moved into the program.
pub const LAUNCH_RIGHTS: u32 = rights::BASIC | rights::SECRETS;

/// Secret bytes, erased (spare capacity included) when dropped. Its capacity is fixed when
/// it is made, so pushing within it never reallocates (and never leaves a copy behind);
/// [`SecretBuf::push`] refuses to grow past it.
pub struct SecretBuf(Vec<u8>);

impl SecretBuf {
    /// An empty buffer that can hold `cap` bytes.
    pub fn with_capacity(cap: usize) -> SecretBuf {
        SecretBuf(Vec::with_capacity(cap))
    }

    /// `len` zero bytes.
    pub fn zeroed(len: usize) -> SecretBuf {
        SecretBuf(alloc::vec![0u8; len])
    }

    /// Appends `b`; `false` (nothing appended) if it does not fit the capacity.
    #[must_use]
    pub fn push(&mut self, b: &[u8]) -> bool {
        if self.0.capacity() - self.0.len() < b.len() {
            return false;
        }
        self.0.extend_from_slice(b);
        true
    }

    /// Removes the last byte (erasing it).
    pub fn pop(&mut self) -> Option<u8> {
        let b = self.0.pop()?;
        // The byte stays in spare capacity: erase it.
        let len = self.0.len();
        // SAFETY: `len < capacity` (a byte was just removed); writing a u8 into the
        // allocation's spare capacity is in bounds and leaves the length unchanged.
        unsafe { self.0.as_mut_ptr().add(len).write_volatile(0) };
        Some(b)
    }

    /// Shortens to `n` bytes, erasing the rest.
    pub fn truncate(&mut self, n: usize) {
        if n < self.0.len() {
            self.0[n..].zeroize();
            self.0.truncate(n);
        }
    }

    pub fn clear(&mut self) {
        self.truncate(0);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }

    /// The underlying vector, for code that fills a pre-sized buffer (never let it grow
    /// beyond its capacity: that would leave a copy in the old allocation).
    pub fn vec_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}

impl Drop for SecretBuf {
    fn drop(&mut self) {
        let cap = self.0.capacity();
        self.0.resize(cap, 0);
        self.0.as_mut_slice().zeroize();
    }
}

impl fmt::Debug for SecretBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBuf([redacted])")
    }
}

/// Makes room for `additional` more bytes in `v` without leaving its old contents behind: when
/// the allocation must grow, the bytes move to a new one and the old one is erased (whole
/// capacity) before it is freed. For buffers that may hold secret bytes (typed input).
pub fn reserve_wiped(v: &mut Vec<u8>, additional: usize) {
    if v.capacity() - v.len() >= additional {
        return;
    }
    let want = (v.len() + additional).max(v.capacity() * 2);
    let mut n = Vec::with_capacity(want);
    n.extend_from_slice(v);
    let cap = v.capacity();
    v.resize(cap, 0);
    v.as_mut_slice().zeroize();
    *v = n;
}

/// Erases a buffer's whole allocation (spare capacity included) and empties it.
pub fn wipe(v: &mut Vec<u8>) {
    let cap = v.capacity();
    v.resize(cap, 0);
    v.as_mut_slice().zeroize();
    v.clear();
}

/// The capability to use the secret store.
///
/// On vibeOS this is a kernel resource handle with the `SECRETS` right and a directory no
/// path-taking syscall can reach. Linux has no such object, so the RustuxOS store is a
/// directory of 0600 files (`$RUSTUXOS_SECRETS`, else `$HOME/.local/share/rustuxos/secrets`,
/// else `/data/.secrets`) written atomically and readable only by the owning user. This is
/// weaker than the vibeOS guard — any same-user process could read the files — and is a
/// documented difference of the port.
pub struct SecretKeeper {
    dir: alloc::string::String,
}

impl fmt::Debug for SecretKeeper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKeeper")
    }
}

fn store_dir() -> alloc::string::String {
    if let Some(d) = crate::env::var("RUSTUXOS_SECRETS") {
        return d;
    }
    if let Some(h) = crate::env::var("HOME") {
        return alloc::format!("{}/.local/share/rustuxos/secrets", h);
    }
    alloc::string::String::from("/data/.secrets")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

impl SecretKeeper {
    /// Access to the store when started with it. On Linux access is a property of the user,
    /// not of a startup capability: present when the store directory can be used.
    pub fn from_startup() -> Option<SecretKeeper> {
        let dir = store_dir();
        crate::fs::create_dir_all(&dir).ok()?;
        Some(SecretKeeper { dir })
    }

    pub fn from_handle(_h: Handle) -> Result<SecretKeeper> {
        SecretKeeper::from_startup().ok_or(Error::ACCESS)
    }

    fn path(&self, name: &str) -> Result<alloc::string::String> {
        if !valid_name(name) {
            return Err(Error::INVALID);
        }
        Ok(crate::fs::path::join(&self.dir, name))
    }

    /// The record `name` (`NOT_FOUND` if there is none).
    pub fn read(&self, name: &str) -> Result<SecretBuf> {
        let p = self.path(name)?;
        let bytes = crate::fs::read(&p)?;
        if bytes.len() > limits::SECRET_MAX {
            return Err(Error::INVALID);
        }
        let mut buf = SecretBuf::with_capacity(limits::SECRET_MAX);
        buf.push(&bytes);
        // The plain copy read from the disk is erased.
        let mut bytes = bytes;
        bytes.as_mut_slice().zeroize();
        Ok(buf)
    }

    /// Creates or replaces the record `name` (written atomically, 0600).
    pub fn write(&self, name: &str, data: &[u8]) -> Result<()> {
        if data.len() > limits::SECRET_MAX {
            return Err(Error::INVALID);
        }
        let p = self.path(name)?;
        crate::fs::create_dir_all(&self.dir)?;
        crate::fs::write_atomic(&p, data)
    }

    /// Removes the record `name` (`NOT_FOUND` if there is none).
    pub fn remove(&self, name: &str) -> Result<()> {
        let p = self.path(name)?;
        crate::fs::remove_file(&p)
    }
}

/// For a launcher that starts one program (the terminal). On Linux there is no movable
/// capability object; access follows the user, so this returns `None` — callers fall back
/// to their own access, which the store directory permissions govern.
pub fn take_for_launch() -> Option<Handle> {
    None
}

/// What a store call failing means, for messages.
pub fn error_text(e: Error) -> &'static str {
    match e {
        Error::NOT_FOUND => "no such record (or no data disk)",
        Error::ACCESS | Error::BAD_HANDLE | Error::WRONG_TYPE => "no access to the key store",
        Error::READ_ONLY => "the data disk is read-only",
        Error::NO_SPACE => "the data disk is full",
        Error::INVALID => "invalid record",
        Error::IO => "disk I/O error",
        _ => "key store error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_buf_never_reallocates() {
        let mut b = SecretBuf::with_capacity(8);
        let p = b.as_slice().as_ptr();
        assert!(b.push(b"12345"));
        assert!(!b.push(b"6789"), "past the capacity: refused");
        assert_eq!(b.as_slice(), b"12345");
        assert!(b.push(b"678"));
        assert!(!b.push(b"9"));
        assert_eq!(b.as_slice().as_ptr(), p);
        assert_eq!(b.pop(), Some(b'8'));
        b.truncate(2);
        assert_eq!(b.as_slice(), b"12");
        assert_eq!(alloc::format!("{b:?}"), "SecretBuf([redacted])");
    }

    #[test]
    fn reserve_wiped_moves_without_growing_in_place() {
        let mut v: Vec<u8> = Vec::with_capacity(4);
        v.extend_from_slice(b"key!");
        let before = v.as_ptr();
        reserve_wiped(&mut v, 0);
        assert_eq!(v.as_ptr(), before, "room already: nothing moves");
        reserve_wiped(&mut v, 10);
        assert!(v.capacity() >= 14);
        assert_eq!(v, b"key!");
        // Now growing within the capacity never reallocates.
        let p = v.as_ptr();
        v.extend_from_slice(b"0123456789");
        assert_eq!(v.as_ptr(), p);
        wipe(&mut v);
        assert!(v.is_empty());
    }
}
