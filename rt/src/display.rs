//! The display: mode info, a framebuffer canvas, presents, pacing and the cursor.
//!
//! Port notes (Rustux kernel): `/dev/fb0` is a CPU-copy framebuffer device — it cannot be
//! mmapped, only written at byte offsets (Linux fbdev semantics), and its mode is fixed by
//! the firmware. So the framebuffer here is a **local anonymous-memory canvas** with the
//! screen's geometry; `present` copies the damage rectangles into `/dev/fb0` with `pwrite`.
//! Presents are synchronous, so `PRESENT_DONE` is always asserted. There is no hardware
//! cursor: `DisplayInfo`'s flags say so and the compositor draws it, like vibeOS on a plain
//! framebuffer.
//!
//! ```ignore
//! let d = Display::take_startup().expect("no display");
//! let mut fb = d.map_framebuffer()?;               // local canvas, u32 pixels
//! // draw into fb.pixels() (row stride fb.stride() pixels), then:
//! d.present(&[Rect::new(0, 0, fb.width(), fb.height())])?;
//! ```

use vibe_abi::{obj, signals};

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle, backing_of};
use crate::process;
use crate::sys;
use crate::time::Instant;

pub use vibe_abi::DisplayInfo;
pub use vibe_abi::DisplayRect as Rect;
pub use vibe_abi::display::{
    CACHE_DEFAULT, CACHE_DEVICE, CACHE_WRITE_COMBINE, CURSOR_SIZE, FLAG_CURSOR_TRACKING,
    FLAG_CURSOR_VISIBLE, FLAG_NO_HW_CURSOR, FORMAT_ARGB8888, FORMAT_XRGB8888, RECTS_MAX,
};

const FBIOGET_VSCREENINFO: u64 = 0x4600;
const FBIOGET_FSCREENINFO: u64 = 0x4602;

/// A display handle — on Linux an open `/dev/fb0` fd behind a `obj::DISPLAY` typed handle.
#[derive(Debug)]
pub struct Display(Handle);

/// Probed mode: geometry + channel layout, filled from fbdev ioctls.
#[derive(Clone, Copy)]
struct Mode {
    width: u32,
    height: u32,
    /// Pixels per row (line_length / 4).
    stride: u32,
    fb_size: u64,
}

fn probe(fd: u64) -> Result<Mode> {
    // fb_var_screeninfo is 160 bytes of u32s; fb_fix_screeninfo 80 bytes.
    let mut var = [0u8; 160];
    sys::ioctl(fd, FBIOGET_VSCREENINFO, var.as_mut_ptr() as u64)?;
    let mut fix = [0u8; 80];
    sys::ioctl(fd, FBIOGET_FSCREENINFO, fix.as_mut_ptr() as u64)?;
    let u32at = |b: &[u8], off: usize| u32::from_ne_bytes(b[off..off + 4].try_into().unwrap());
    let width = u32at(&var, 0);
    let height = u32at(&var, 4);
    let bpp = u32at(&var, 24);
    let line_length = u32at(&fix, 48);
    let smem_len = u32at(&fix, 24);
    if width == 0 || height == 0 || bpp != 32 || line_length % 4 != 0 {
        return Err(Error::UNSUPPORTED);
    }
    Ok(Mode {
        width,
        height,
        stride: line_length / 4,
        fb_size: smem_len as u64,
    })
}

impl Display {
    pub fn from_handle(h: Handle) -> Self {
        Display(h)
    }

    pub fn into_handle(self) -> Handle {
        self.0
    }

    /// The display handle passed at process start (init gets the original; children get what
    /// their parent hands them).
    pub fn take_startup() -> Option<Display> {
        process::take_startup_handle_of_type(obj::DISPLAY).map(Display)
    }

    /// Opens `/dev/fb0` directly — how init obtains the display in the first place.
    pub fn open_fb0() -> Result<Display> {
        let fd = sys::openat(
            sys::AT_FDCWD,
            b"/dev/fb0\0",
            sys::open_flags::O_RDWR | sys::open_flags::O_CLOEXEC,
            0,
        )?;
        let h = crate::handle::register(obj::DISPLAY, Backing::Fd { fd, aux: 0 })?;
        Ok(Display(h))
    }

    /// A new handle with `rights` (`vibe_abi::rights::SAME` keeps them).
    pub fn duplicate(&self, rights: u32) -> Result<Display> {
        self.0.duplicate(rights).map(Display)
    }

    fn fd(&self) -> Result<u64> {
        match backing_of(self.0.raw())? {
            (_, Backing::Fd { fd, .. }) => Ok(fd),
            _ => Err(Error::WRONG_TYPE),
        }
    }

    /// Mode, pacing hint, cursor state, sequence numbers (clears `MODE_CHANGED`).
    pub fn info(&self) -> Result<DisplayInfo> {
        let m = probe(self.fd()?)?;
        let mut i = DisplayInfo::default();
        i.width = m.width;
        i.height = m.height;
        i.stride = m.stride * 4;
        i.fb_size = m.fb_size;
        i.format = FORMAT_XRGB8888;
        // No hardware cursor, no modesetting, no kernel-side cursor tracking on fbdev:
        // the compositor draws the cursor itself.
        i.flags = FLAG_NO_HW_CURSOR;
        let _ = (FLAG_CURSOR_VISIBLE, FLAG_CURSOR_TRACKING, FORMAT_ARGB8888);
        Ok(i)
    }

    /// Maps the framebuffer canvas read/write. On Linux this is a **local** anonymous
    /// memory canvas with the screen geometry — the compositor owns the only copy.
    pub fn map_framebuffer(&self) -> Result<Framebuffer> {
        self.map_framebuffer_with(CACHE_DEFAULT)
    }

    /// Maps the current framebuffer with memory type `cache` (accepted, ignored: memory
    /// type is meaningless for a local canvas).
    pub fn map_framebuffer_with(&self, _cache: u32) -> Result<Framebuffer> {
        let m = probe(self.fd()?)?;
        let len = (m.stride as usize) * (m.height as usize) * 4;
        let p = sys::mmap_anon(len)?;
        Ok(Framebuffer {
            addr: p as usize,
            len,
            width: m.width,
            height: m.height,
            stride: m.stride as usize,
            mode_serial: 0,
        })
    }

    /// Copies the damage rectangles of the canvas into `/dev/fb0`. `pixels` must be the
    /// canvas base (the compositor passes `fb.as_mut_ptr()`); returns the present sequence
    /// number — trivially increasing since presents complete synchronously.
    pub fn present_canvas(&self, pixels: *const u32, stride: usize, damage: &[Rect]) -> Result<u64> {
        let fd = self.fd()?;
        // Clip every rectangle to the real screen: damage rects derive from client-controlled
        // window geometry, and an out-of-bounds one would otherwise read past the canvas.
        // (Two ioctls per present are noise next to the frame copy itself.)
        let m = probe(fd)?;
        let sw = m.stride.min(stride as u32);
        let sh = m.height;
        // The kernel's fbcon writes/scrolls the same framebuffer with no way to suspend it
        // from userspace yet (no KDSETMODE — kernel-side gap), so stray kernel text can
        // clobber any rows at any time. The compositor mixes a periodic full-screen rect
        // into its damage list to repair that; between repairs we honor real damage —
        // repainting 4 MiB per frame made pointer motion unusably sluggish.
        static SEQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        for r in damage.iter().take(RECTS_MAX) {
            if r.x >= sw || r.y >= sh {
                continue;
            }
            let w = r.w.min(sw - r.x);
            let yend = (r.y as u64 + r.h as u64).min(sh as u64) as u32;
            // A full-width rect on a matching-pitch canvas is one contiguous span —
            // a single positioned write instead of a seek+write per row.
            let whole = r.x == 0 && w == sw && stride as u32 == m.stride;
            let mut row = r.y;
            while row < yend {
                let off = (row as u64) * (m.stride as u64) * 4 + (r.x as u64) * 4;
                let rows = if whole { yend - r.y } else { 1 };
                let len = (w as usize) * 4 * rows as usize;
                // SAFETY: the span is clipped to the screen, the canvas is stride*height
                // pixels (contiguous when pitch matches), and the caller guarantees
                // `pixels` is that canvas' base; the kernel copies the slice synchronously
                // and does not retain it.
                let src = unsafe {
                    core::slice::from_raw_parts(
                        (pixels as *const u8).add((row as usize) * stride * 4 + (r.x as usize) * 4),
                        len,
                    )
                };
                // The kernel's fbdev write path is positional (lseek+write at the OFD
                // position; pwrite answers ESPIPE for char devices, like Linux). The
                // compositor owns this fd exclusively and is single-threaded, so the
                // seek/write pair is race-free here. Raw write: the seqpacket chunk cap
                // in fd_write does not apply to a character device.
                sys::lseek(fd, off as i64, 0)?;
                let mut done = 0usize;
                while done < len {
                    match sys::fd_write_raw(fd, &src[done..]) {
                        Ok(0) => break,
                        Ok(n) => done += n,
                        Err(e) => return Err(e),
                    }
                }
                row += rows;
            }
        }
        Ok(SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1)
    }

    /// Queues `damage` for the host to copy to the screen. Without the canvas pointer this
    /// entry point cannot copy anything — it exists for source compatibility and returns
    /// the sequence number; the compositor uses [`present_canvas`].
    pub fn present(&self, _damage: &[Rect]) -> Result<u64> {
        Ok(0)
    }

    /// True when every submitted present has completed — always, writes are synchronous.
    pub fn is_present_done(&self) -> bool {
        true
    }

    /// Blocks until every submitted present has completed (returns immediately).
    pub fn wait_present_done(&self, _deadline: Option<Instant>) -> Result<()> {
        let _ = signals::PRESENT_DONE;
        Ok(())
    }

    /// No hardware cursor exists on fbdev — accepted as a no-op so compositors can share
    /// code paths; the software cursor is drawn into the canvas instead.
    pub fn set_cursor(&self, _image: &[u32], _hot_x: u32, _hot_y: u32) -> Result<()> {
        Ok(())
    }

    pub fn move_cursor(&self, _x: i32, _y: i32) -> Result<()> {
        Ok(())
    }

    pub fn hide_cursor(&self) -> Result<()> {
        Ok(())
    }

    /// No kernel cursor tracking exists; always reports the previous setting as `false`.
    pub fn track_cursor(&self, _on: bool) -> Result<bool> {
        Ok(false)
    }

    /// fbdev modes are fixed by the firmware here — refused.
    pub fn set_mode(&self, _width: u32, _height: u32) -> Result<()> {
        Err(Error::UNSUPPORTED)
    }

    /// The framebuffer as a memory object. On Linux the framebuffer is a CPU-copy device
    /// with no object identity, so this is a fresh anonymous VMO of the framebuffer's size:
    /// a stand-in for source compatibility (tests inspect its info and mapping
    /// permissions), NOT live screen memory — writes through it never reach the display.
    /// `cache` is accepted and ignored. Rights are not reducible in the port (documented
    /// weakening): the returned VMO always carries full access.
    pub fn framebuffer_vmo(&self, _cache: u32) -> Result<crate::vmo::Vmo> {
        let m = probe(self.fd()?)?;
        crate::vmo::Vmo::create(m.fb_size as usize)
    }
}

impl AsHandle for Display {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}

/// A mapped framebuffer canvas (freed on drop). Same drawing contract as vibeOS: shared
/// memory semantics, row-major u32 pixels, `stride() * height()` of them.
#[derive(Debug)]
pub struct Framebuffer {
    addr: usize,
    len: usize,
    width: u32,
    height: u32,
    stride: usize,
    mode_serial: u32,
}

impl Framebuffer {
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Pixels (not bytes) per row.
    pub fn stride(&self) -> usize {
        self.stride
    }

    pub fn mode_serial(&self) -> u32 {
        self.mode_serial
    }

    /// The whole screen: `stride() * height()` pixels, row-major.
    pub fn pixels(&mut self) -> &mut [u32] {
        let n = self.stride * self.height as usize;
        // SAFETY: the canvas is a private anonymous mapping of `len` bytes owned by self;
        // `&mut self` makes this the only slice handed out over it.
        unsafe { core::slice::from_raw_parts_mut(self.addr as *mut u32, n) }
    }

    /// Raw pointer to pixel (0, 0).
    pub fn as_mut_ptr(&self) -> *mut u32 {
        self.addr as *mut u32
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        let _ = sys::munmap(self.addr as *mut u8, self.len);
    }
}
