//! Connected clients: their channel, the buffers they attached, and an
//! outbox for events their channel could not take yet.
//!
//! Robustness rules (the compositor must never block on, or crash because of, a client):
//! * reads are bounded per client per loop iteration ([`READ_BUDGET`]) and commits per
//!   frame ([`COMMIT_BUDGET`]): a client over its commit budget is not read again until the
//!   next frame, so a commit flood back-pressures the flooder through its full channel;
//! * writes never block: a full channel queues encoded events in the outbox (flushed on
//!   `WRITABLE`); more than [`OUTBOX_MAX`] queued events disconnects the client;
//! * attached buffers are validated against the real VMO size; pixels are copied out of the
//!   client's live memory with `process_vm_readv` at commit time (the client may be drawing
//!   concurrently — the copy is a snapshot in content, never a memory-safety hazard).

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use vibe_rt::channel::Channel;
use vibe_rt::vmo::Vmo;
use vibe_rt::{Error, Handle};
use vibe_wm::{ClientId, ClientMemory};

/// Messages read from one client per loop iteration.
pub const READ_BUDGET: u32 = 32;
/// Commits accepted from one client per composited frame.
pub const COMMIT_BUDGET: u32 = 8;
/// Undeliverable events queued per client before it is disconnected.
pub const OUTBOX_MAX: usize = 512;

/// A buffer the client attached: its VMO handle (the engine knows it by `raw`), validated
/// against the declared geometry. Pixels are read through the VMO at commit time.
pub struct Buffer {
    pub raw: u32,
    vmo: Vmo,
    bytes: usize,
    ok: bool,
}

impl Buffer {
    /// Takes ownership of an attached handle and validates it as a VMO of at least
    /// `stride * height` pixels (`w <= stride`). Otherwise the buffer is kept invalid (so
    /// the engine's later `ReleaseBuffer` closes it) and `false` is returned.
    pub fn attach(handle: Handle, w: u32, h: u32, stride: u32) -> (Buffer, bool) {
        let raw = handle.raw();
        let vmo = Vmo::from_handle(handle);
        let need = (stride as usize)
            .checked_mul(h as usize)
            .and_then(|p| p.checked_mul(4))
            .filter(|&b| w >= 1 && h >= 1 && stride >= w && b <= vibe_rt::abi::limits::VMO_MAX);
        // `info` fails with WRONG_TYPE for anything but a VMO.
        let size = vmo.info().map_or(0, |i| i.size as usize);
        let ok = need.is_some_and(|n| size >= n);
        (
            Buffer {
                raw,
                vmo,
                bytes: if ok { need.unwrap_or(0) } else { 0 },
                ok,
            },
            ok,
        )
    }
}

pub struct Client {
    pub id: ClientId,
    pub ch: Channel,
    pub pid: u64,
    pub buffers: Vec<Buffer>,
    pub outbox: VecDeque<Vec<u8>>,
    /// Commits read since the last composited frame.
    pub commits: u32,
    /// Set when the client must be dropped at the end of the loop iteration.
    pub dead: bool,
}

impl Client {
    pub fn new(id: ClientId, ch: Channel, pid: u64) -> Client {
        Client {
            id,
            ch,
            pid,
            buffers: Vec::new(),
            outbox: VecDeque::new(),
            commits: 0,
            dead: false,
        }
    }

    /// True while the client may be read (not dead, under its commit budget).
    pub fn readable(&self) -> bool {
        !self.dead && self.commits < COMMIT_BUDGET
    }

    /// Sends an encoded event, queueing it if the channel is full. Never blocks.
    pub fn send(&mut self, bytes: &[u8]) {
        if self.dead {
            return;
        }
        if self.outbox.is_empty() {
            match self.ch.write(bytes, &mut Vec::new()) {
                Ok(()) => return,
                Err(Error::SHOULD_WAIT) => {}
                Err(_) => {
                    self.dead = true;
                    return;
                }
            }
        }
        if self.outbox.len() >= OUTBOX_MAX {
            vibe_rt::println!(
                "compositor: client {} (pid {}) is not reading its events, disconnecting",
                self.id.0,
                self.pid
            );
            self.dead = true;
            self.outbox.clear();
            return;
        }
        self.outbox.push_back(Vec::from(bytes));
    }

    /// Writes queued events until the channel is full again.
    pub fn flush(&mut self) {
        while let Some(m) = self.outbox.front() {
            match self.ch.write(m, &mut Vec::new()) {
                Ok(()) => {
                    self.outbox.pop_front();
                }
                Err(Error::SHOULD_WAIT) => return,
                Err(_) => {
                    self.dead = true;
                    self.outbox.clear();
                    return;
                }
            }
        }
    }

    pub fn release(&mut self, raw: u32) {
        self.buffers.retain(|b| b.raw != raw);
    }
}

/// Read-only view of the client table handed to the engine as its `ClientMemory`.
pub struct Memory<'a>(pub &'a [Client]);

impl ClientMemory for Memory<'_> {
    fn read(&self, client: ClientId, buffer: u32, offset: usize, dst: &mut [u32]) -> bool {
        let Some(c) = self.0.iter().find(|c| c.id == client) else {
            return false;
        };
        let Some(b) = c.buffers.iter().find(|b| b.raw == buffer) else {
            return false;
        };
        if !b.ok {
            return false;
        }
        let in_bounds = offset
            .checked_add(dst.len())
            .and_then(|end| end.checked_mul(4))
            .is_some_and(|end| end <= b.bytes);
        if !in_bounds {
            return false;
        }
        // Live copy out of the client's memory (process_vm_readv inside read_at): the same
        // snapshot semantics the vibeOS volatile copy has — content may race the client's
        // drawing, safety never does.
        // SAFETY: dst is a valid writable slice of u32 (4-byte aligned, sized len*4).
        let bytes = unsafe {
            core::slice::from_raw_parts_mut(dst.as_mut_ptr() as *mut u8, dst.len() * 4)
        };
        b.vmo.read_at(offset * 4, bytes).is_ok()
    }
}
