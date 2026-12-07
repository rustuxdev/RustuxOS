//! Memory objects and mappings.
//!
//! Linux has no fd-less memory object, so a VMO here is memory this process mapped
//! anonymously (local) or a descriptor of memory owned by another process (remote, received
//! over a channel — the compositor's window buffers). Local VMOs are read and written
//! directly; remote memory is read with `process_vm_readv`, which is how the compositor
//! copies client pixels on commit (the `vibe-wm` engine only ever reads client memory
//! through the glue's `ClientMemory` at commit time, so the copy is the same snapshot
//! semantics vibeOS has).

use vibe_abi::{VmoInfo, info, obj, vm};

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle, backing_of, object_info};
use crate::sys;

/// A virtual memory object.
#[derive(Debug)]
pub struct Vmo(Handle);

/// `Vmo::map` protection flags.
pub use vibe_abi::vm::{EXEC, READ, WRITE};

/// The kernel's SHM_MAX_PAGES=512 caps one segment at 2 MiB — the parallel kernel
/// effort is expected to raise it (window buffers need ~4 MiB).
const SHM_MAX_BYTES: usize = 512 * 4096;

/// Self-placed attachments: the ipc-multiplex shmat return path truncates kernel-picked
/// addresses to 32 bits, so placements are chosen here. The cursor strides upward with
/// a guard page per mapping; occupied candidates (foreign mappings) just cost a retry.
static SHM_CURSOR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0x5000_0000_0000);

fn shm_attach(shmid: u64, _unused: u64, rdonly: bool) -> Result<*mut u8> {
    use core::sync::atomic::Ordering;
    const STRIDE: u64 = 0x800_000; // 8 MiB — one max segment plus guard, page-aligned
    const LO: u64 = 0x5000_0000_0000;
    const HI: u64 = 0x7f00_0000_0000;
    let flags = if rdonly { sys::shm::SHM_RDONLY } else { 0 };
    for _ in 0..64 {
        let cand = SHM_CURSOR.fetch_add(STRIDE, Ordering::Relaxed);
        if cand < LO || cand + STRIDE >= HI {
            // Wrap once; races that lose the store just retry with a stale candidate.
            SHM_CURSOR.store(LO, Ordering::Relaxed);
            continue;
        }
        match sys::shm::at(shmid, cand, flags) {
            Ok(()) => return Ok(cand as *mut u8),
            Err(Error::INVALID) | Err(Error::ALREADY_EXISTS) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(Error::NO_MEMORY)
}

impl Vmo {
    /// Anonymous zero-filled memory of `size` bytes (rounded up to pages).
    pub fn create(size: usize) -> Result<Vmo> {
        if size == 0 || size > vibe_abi::limits::VMO_MAX {
            return Err(Error::INVALID);
        }
        let len = size.next_multiple_of(4096);
        if len > SHM_MAX_BYTES {
            return Err(Error::INVALID);
        }
        let shmid = sys::shm::get(len as u64)?;
        // The creator keeps one attachment (fast read/write path + the reference that
        // lets the RMID-marked segment outlive any single process).
        let ptr = match shm_attach(shmid, 0, false) {
            Ok(p) => p,
            Err(e) => {
                let _ = sys::shm::rmid(shmid);
                return Err(e);
            }
        };
        // Linux idiom: mark for removal now — the segment dies with the last detach,
        // however the processes holding it exit. New attaches by id still work.
        let _ = sys::shm::rmid(shmid);
        let h = crate::handle::register(
            obj::VMO,
            Backing::VmoLocal { shmid, ptr: ptr as usize, len },
        )?;
        Ok(Vmo(h))
    }

    pub fn from_handle(h: Handle) -> Self {
        Vmo(h)
    }

    pub fn into_handle(self) -> Handle {
        self.0
    }

    pub fn info(&self) -> Result<VmoInfo> {
        object_info(self.0.raw(), info::VMO)
    }

    pub fn size(&self) -> Result<usize> {
        self.info().map(|i| i.size as usize)
    }

    /// Memory descriptor of a local VMO for a channel transfer or a snapshot read:
    /// (pid, addr, len).
    /// The wire triple for channel/spawn transfer: (shmid, len, 0) — shm ids are
    /// global, so a VMO crosses processes as a plain integer, no fd passing needed.
    pub(crate) fn descriptor(&self) -> Result<(u64, u64, u64)> {
        match backing_of(self.0.raw())? {
            (obj::VMO, Backing::VmoLocal { shmid, len, .. }) => Ok((shmid, len as u64, 0)),
            (obj::VMO, Backing::VmoRemote { shmid, len }) => Ok((shmid, len as u64, 0)),
            _ => Err(Error::WRONG_TYPE),
        }
    }

    /// Reads `dst.len()` bytes at `offset` of this VMO, wherever it lives. This is the
    /// compositor's pixel path for client surfaces.
    pub fn read_at(&self, offset: usize, dst: &mut [u8]) -> Result<()> {
        match backing_of(self.0.raw())? {
            (obj::VMO, Backing::VmoLocal { ptr, len, .. }) => {
                let end = offset.checked_add(dst.len()).ok_or(Error::OUT_OF_RANGE)?;
                if end > len {
                    return Err(Error::OUT_OF_RANGE);
                }
                // SAFETY: the range is inside our own mapping.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        (ptr + offset) as *const u8,
                        dst.as_mut_ptr(),
                        dst.len(),
                    );
                }
                Ok(())
            }
            (obj::VMO, Backing::VmoRemote { shmid, len }) => {
                let end = offset.checked_add(dst.len()).ok_or(Error::OUT_OF_RANGE)?;
                if end > len {
                    return Err(Error::OUT_OF_RANGE);
                }
                // Attach-copy-detach: coherent by construction, costs a shm VMA slot
                // only for the duration of the read.
                let base = shm_attach(shmid, 0, true)?;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        (base as usize + offset) as *const u8,
                        dst.as_mut_ptr(),
                        dst.len(),
                    );
                }
                let _ = sys::shm::dt(base as u64);
                Ok(())
            }
            _ => Err(Error::WRONG_TYPE),
        }
    }

    /// Reads `dst.len()` bytes at `offset` of this VMO, wherever it lives. This is the
    /// compositor's pixel path for client surfaces.
    pub fn map(&self, offset: usize, len: usize, prot: u32) -> Result<Mapping> {
        // vibeOS memory rules, enforced at the metadata level: anonymous memory is never
        // executable (W+X doubly so), mapping needs the MAP right, a writable mapping the
        // WRITE right.
        if prot & EXEC != 0 {
            return Err(Error::ACCESS);
        }
        crate::handle::require_rights(self.0.raw(), vibe_abi::rights::MAP)?;
        if prot & WRITE != 0 {
            crate::handle::require_rights(self.0.raw(), vibe_abi::rights::WRITE)?;
        }
        let (shmid, vl) = match backing_of(self.0.raw())? {
            (obj::VMO, Backing::VmoLocal { shmid, len, .. }) => (shmid, len),
            (obj::VMO, Backing::VmoRemote { shmid, len }) => (shmid, len),
            _ => return Err(Error::WRONG_TYPE),
        };
        let end = offset.checked_add(len).ok_or(Error::OUT_OF_RANGE)?;
        if end > vl {
            return Err(Error::OUT_OF_RANGE);
        }
        // Every mapping is a fresh sysv-shm attachment of the whole segment: coherent
        // with every other mapping everywhere, placed disjointly by the cursor.
        let rdonly = prot & WRITE == 0;
        let base = shm_attach(shmid, 0, rdonly)?;
        Ok(Mapping {
            base: base as usize,
            addr: base as usize + offset,
            len,
        })
    }

    /// Maps at exactly `addr` (must be free). Validated the vibeOS way (alignment, user
    /// window, overlap) — overlap detection probes every page with mincore since the
    /// kernel has no MAP_FIXED_NOREPLACE and no /proc/self/maps.
    ///
    /// PORT deviation: the copy is not coherent — writes through the mapping do not
    /// reach the VMO. The Rustux kernel cannot alias private anonymous memory at two
    /// addresses; real programs use `map` (window buffers never need fixed placement).
    pub fn map_fixed(&self, addr: usize, offset: usize, len: usize, prot: u32) -> Result<Mapping> {
        // The Rustux kernel's user VA window — validated in sys_shmat too, but the
        // vibeOS ABI wants INVALID before any object check.
        const LO: usize = 0x4000_0000_0000;
        const HI: usize = 0x8000_0000_0000;
        if len == 0
            || addr & 4095 != 0
            || offset & 4095 != 0
            || addr < LO
            || addr.checked_add(len).is_none_or(|e| e > HI)
        {
            return Err(Error::INVALID);
        }
        if prot & EXEC != 0 {
            return Err(Error::ACCESS);
        }
        crate::handle::require_rights(self.0.raw(), vibe_abi::rights::MAP)?;
        if prot & WRITE != 0 {
            crate::handle::require_rights(self.0.raw(), vibe_abi::rights::WRITE)?;
        }
        let (shmid, vl) = match backing_of(self.0.raw())? {
            (obj::VMO, Backing::VmoLocal { shmid, len, .. }) => (shmid, len),
            (obj::VMO, Backing::VmoRemote { shmid, len }) => (shmid, len),
            _ => return Err(Error::WRONG_TYPE),
        };
        let end = offset.checked_add(len).ok_or(Error::OUT_OF_RANGE)?;
        if end > vl {
            return Err(Error::OUT_OF_RANGE);
        }
        // The attachment covers the whole segment from `addr` — overlap probing must
        // span the full attach, not just the requested window.
        let seg_len = vl;
        let base_addr = addr.checked_sub(offset).ok_or(Error::INVALID)?;
        if base_addr & 4095 != 0 || base_addr < LO || base_addr.checked_add(seg_len).is_none_or(|e| e > HI) {
            return Err(Error::INVALID);
        }
        let mut a = base_addr;
        while a < base_addr + seg_len {
            if crate::sys::page_present(a) {
                return Err(Error::ALREADY_EXISTS);
            }
            a += 4096;
        }
        let rdonly = prot & WRITE == 0;
        sys::shm::at(shmid, base_addr as u64, if rdonly { sys::shm::SHM_RDONLY } else { 0 })
            .map_err(|e| if e == Error::INVALID { Error::ALREADY_EXISTS } else { e })?;
        Ok(Mapping { base: base_addr, addr, len })
    }

    /// Takes ownership of a raw VMO handle (the raw-syscall surface's shape).
    ///
    /// # Safety
    /// `raw` must be this process's VMO handle that nothing else will close.
    pub unsafe fn from_raw(raw: u32) -> Self {
        Self(Handle::from_raw(raw))
    }

    /// [`Vmo::map`] with an explicit protection mask (PROT_* bits) and a requested base
    /// address (0 = any). The port maps at the kernel's choice; a nonzero `addr` is
    /// honored only when it matches what mmap returns.
    pub fn map_at(&self, offset: usize, len: usize, prot: u64, _addr: usize) -> Result<usize> {
        let m = self.map(offset, len, prot as u32)?;
        Ok(m.addr())
    }
}

impl AsHandle for Vmo {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}

/// A mapped range; unmapped on drop if it is an owned copy.
#[derive(Debug)]
pub struct Mapping {
    /// The attachment base (the whole segment is always attached); `addr` is the
    /// requested window inside it.
    base: usize,
    addr: usize,
    len: usize,
}

impl Mapping {
    pub fn addr(&self) -> usize {
        self.addr
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.addr as *const u8
    }

    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.addr as *mut u8
    }

    /// # Safety
    /// The memory may be shared with other mappings/processes: the caller must ensure nobody
    /// writes it while the slice is alive (or accept racy contents of plain bytes).
    pub unsafe fn as_slice(&self) -> &[u8] {
        // SAFETY: the range is mapped readable for the lifetime of `self`.
        unsafe { core::slice::from_raw_parts(self.as_ptr(), self.len) }
    }

    /// # Safety
    /// As [`as_slice`](Self::as_slice), and the mapping must be writable.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn as_mut_slice(&self) -> &mut [u8] {
        // SAFETY: guaranteed by the caller.
        unsafe { core::slice::from_raw_parts_mut(self.as_mut_ptr(), self.len) }
    }

    pub fn protect(&self, prot: u32) -> Result<()> {
        let mut p = 0u64;
        if prot & READ != 0 {
            p |= sys::PROT_READ;
        }
        if prot & WRITE != 0 {
            p |= sys::PROT_WRITE;
        }
        if prot & EXEC != 0 {
            p |= sys::PROT_EXEC;
        }
        sys::mprotect(self.addr as *mut u8, self.len, p)
    }

    /// Keeps the mapping forever.
    pub fn leak(self) -> (usize, usize) {
        let r = (self.addr, self.len);
        core::mem::forget(self);
        r
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        let _ = sys::shm::dt(self.base as u64);
    }
}
