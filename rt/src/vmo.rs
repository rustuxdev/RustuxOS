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

impl Vmo {
    /// Anonymous zero-filled memory of `size` bytes (rounded up to pages).
    pub fn create(size: usize) -> Result<Vmo> {
        if size == 0 || size > vibe_abi::limits::VMO_MAX {
            return Err(Error::INVALID);
        }
        let len = size.next_multiple_of(4096);
        let p = sys::mmap_anon(len)?;
        crate::handle::backing_register(p as usize, len);
        let h = crate::handle::register(
            obj::VMO,
            Backing::VmoLocal {
                ptr: p as usize,
                len,
            },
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
    pub(crate) fn descriptor(&self) -> Result<(u64, u64, u64)> {
        match backing_of(self.0.raw())? {
            (obj::VMO, Backing::VmoLocal { ptr, len }) => {
                Ok((crate::start::pid(), ptr as u64, len as u64))
            }
            (obj::VMO, Backing::VmoRemote { pid, addr, len }) => Ok((pid, addr, len)),
            _ => Err(Error::WRONG_TYPE),
        }
    }

    /// Reads `dst.len()` bytes at `offset` of this VMO, wherever it lives. This is the
    /// compositor's pixel path for client surfaces.
    pub fn read_at(&self, offset: usize, dst: &mut [u8]) -> Result<()> {
        match backing_of(self.0.raw())? {
            (obj::VMO, Backing::VmoLocal { ptr, len }) => {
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
            (obj::VMO, Backing::VmoRemote { pid, addr, len }) => {
                if offset as u64 + dst.len() as u64 > len {
                    return Err(Error::OUT_OF_RANGE);
                }
                // process_vm_readv iovecs
                #[repr(C)]
                struct IOVec {
                    base: u64,
                    len: u64,
                }
                let local = IOVec {
                    base: dst.as_mut_ptr() as u64,
                    len: dst.len() as u64,
                };
                let remote = IOVec {
                    base: addr + offset as u64,
                    len: dst.len() as u64,
                };
                let n = sys::process_vm_readv(
                    pid,
                    &local as *const IOVec as u64,
                    1,
                    &remote as *const IOVec as u64,
                    1,
                )?;
                if n as usize != dst.len() {
                    return Err(Error::IO);
                }
                Ok(())
            }
            _ => Err(Error::WRONG_TYPE),
        }
    }

    /// Maps `len` bytes from `offset` with `prot` (`READ | WRITE | EXEC`, never W and X).
    ///
    /// A local VMO is already memory of this process, so the mapping is a borrow of its
    /// pages (dropping it unmaps nothing). A remote VMO cannot be mapped — Linux shared
    /// memory cannot attach another process's anonymous memory — so the mapping is a fresh
    /// private copy taken now (a snapshot; commits after it are not visible). The compositor
    /// does not use this: it reads through `read_at` at commit time.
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
        match backing_of(self.0.raw())? {
            (obj::VMO, Backing::VmoLocal { ptr, len: vl }) => {
                let end = offset.checked_add(len).ok_or(Error::OUT_OF_RANGE)?;
                if end > vl {
                    return Err(Error::OUT_OF_RANGE);
                }
                if prot & WRITE != 0 {
                    // writable is fine — it's our own memory either way
                }
                // Apply the requested protection to the borrowed pages — the
                // backing is created RW, and borrows conflate mapping with
                // backing, so this is the only place a read-only mapping can
                // become one. PORT deviation: overlapping borrows share the
                // pages' current protection (last mapper wins) until the
                // shm-backed redesign lands.
                let mlen = len.next_multiple_of(vm::PAGE_SIZE).min(vl - offset);
                // Protections apply only when no live overlapping borrow disagrees
                // — shared pages cannot be both writable and not (the borrow-model
                // conflation; the shm redesign resolves it).
                if !crate::handle::backing_prot_conflicts(ptr, offset, mlen, prot & WRITE != 0) {
                    let mut pf = 0u64;
                    if prot & READ != 0 {
                        pf |= sys::PROT_READ;
                    }
                    if prot & WRITE != 0 {
                        pf |= 2; // PROT_WRITE
                    }
                    sys::mprotect((ptr + offset) as *mut u8, mlen, pf)?;
                }
                crate::handle::backing_borrow_inc_ranged(ptr, offset, mlen, prot & WRITE != 0);
                Ok(Mapping {
                    addr: ptr + offset,
                    len: mlen,
                    owned: false,
                    backing: ptr,
                    can_write: crate::handle::has_rights(self.0.raw(), vibe_abi::rights::WRITE),
                })
            }
            (obj::VMO, Backing::VmoRemote { .. }) => {
                let plen = len.next_multiple_of(vm::PAGE_SIZE);
                let p = sys::mmap_anon(plen)?;
                let slice = core::ptr::slice_from_raw_parts_mut(p, plen);
                // SAFETY: fresh mapping of plen bytes.
                let dst = unsafe { &mut *slice };
                if let Err(e) = self.read_at(offset, &mut dst[..len.min(plen)]) {
                    let _ = sys::munmap(p, plen);
                    return Err(e);
                }
                crate::sys::register_owned(p as usize, plen);
                Ok(Mapping {
                    addr: p as usize,
                    len: plen,
                    owned: true,
                    can_write: prot & WRITE != 0,
                    backing: 0,
                })
            }
            _ => Err(Error::WRONG_TYPE),
        }
    }

    /// Maps at exactly `addr` (must be free). Validated the vibeOS way (alignment, user
    /// window, overlap) — overlap detection probes every page with mincore since the
    /// kernel has no MAP_FIXED_NOREPLACE and no /proc/self/maps.
    ///
    /// PORT deviation: the copy is not coherent — writes through the mapping do not
    /// reach the VMO. The Rustux kernel cannot alias private anonymous memory at two
    /// addresses; real programs use `map` (window buffers never need fixed placement).
    pub fn map_fixed(&self, addr: usize, offset: usize, len: usize, prot: u32) -> Result<Mapping> {
        // The Rustux kernel's user VA window — the mmap validation in sys_mmap.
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
        backing_of(self.0.raw()).and_then(|(t, _)| if t == obj::VMO { Ok(()) } else { Err(Error::WRONG_TYPE) })?;
        // Overlap probe: any already-mapped page in the range is ALREADY_EXISTS.
        let plen = len.next_multiple_of(vm::PAGE_SIZE);
        if crate::sys::page_present(addr) {
            for probe in [0x4000_0000_0000usize, 0x5000_0000_0000, 0x6000_0000_0000, 0x7000_0000_0000, 0x7fff_0000_0000] {
                crate::println!("probe {:#x} -> {}", probe, crate::sys::page_present(probe));
            }
        }
        let mut a = addr;
        while a < addr + plen {
            if crate::sys::page_present(a) {
                return Err(Error::ALREADY_EXISTS);
            }
            a += 4096;
        }
        // Fresh fixed anonymous mapping, initialised with the VMO's contents.
        let mut pf = 0u64;
        if prot & READ != 0 { pf |= sys::PROT_READ; }
        if prot & WRITE != 0 { pf |= 2; } // PROT_WRITE
        let p = sys::mmap_fixed_anon(addr, plen, pf)?;
        let slice = core::ptr::slice_from_raw_parts_mut(p, plen);
        // SAFETY: fresh mapping of plen bytes at addr.
        let dst = unsafe { &mut *slice };
        if let Err(e) = self.read_at(offset, &mut dst[..len.min(plen)]) {
            let _ = sys::munmap(p, plen);
            return Err(e);
        }
        crate::sys::register_owned(p as usize, plen);
        Ok(Mapping {
            addr: p as usize,
            len: plen,
            owned: true,
            can_write: prot & WRITE != 0,
            backing: 0,
        })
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
    addr: usize,
    len: usize,
    owned: bool,
    /// The handle this mapping was made through carried WRITE — the mapping
    /// may become writable later (vibeOS protect rule). Anonymous memory can
    /// never become executable regardless.
    can_write: bool,
    /// Base of the backing this borrow aliases (0 for owned copies) — the
    /// lifetime ledger key released on drop.
    backing: usize,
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
        // vibeOS memory rules: anonymous memory is never executable, and a
        // mapping can gain write only if its handle had the WRITE right.
        if prot & EXEC != 0 {
            return Err(Error::ACCESS);
        }
        if prot & WRITE != 0 && !self.can_write {
            return Err(Error::ACCESS);
        }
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
        if self.owned {
            let _ = sys::munmap(self.addr as *mut u8, self.len);
        } else if self.backing != 0 {
            crate::handle::backing_borrow_dec_ranged(self.backing, self.addr - self.backing);
        }
    }
}
