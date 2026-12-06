//! Input: the event queue (keyboard, tablet, mouse in evdev numbering), device enumeration
//! and a US keyboard layout.
//!
//! Port notes (Rustux kernel): an input queue is an open `/dev/input/eventN` fd — the
//! kernel delivers Linux `struct input_event` records (24 bytes) already in evdev
//! numbering, which [`InputEvent`] mirrors one to one. The kernel currently forwards
//! keyboard events only (EV_REL/EV_ABS are decoded here but nothing generates them yet —
//! when the kernel input session grows pointer events they appear unchanged).
//!
//! ```ignore
//! let q = InputQueue::take_startup().expect("no input");
//! let mut evs = [InputEvent::default(); 64];
//! loop {
//!     q.as_handle().wait(signals::READABLE, None)?;      // or wait_many with other handles
//!     let n = q.read(&mut evs)?;                         // never blocks; 0 = empty
//!     for e in &evs[..n] { /* EV_KEY / EV_ABS / EV_SYN ... */ }
//! }
//! ```

use alloc::vec::Vec;

use vibe_abi::obj;

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle, backing_of};
use crate::process;
use crate::sys;

pub use vibe_abi::input::*;
pub use vibe_abi::{AbsAxis, InputDeviceInfo, InputEvent, InputQueueInfo};

/// An input queue handle (`obj::INPUT_QUEUE`) — an evdev fd. Wait for `signals::READABLE`.
#[derive(Debug)]
pub struct InputQueue(Handle);

impl InputQueue {
    pub fn from_handle(h: Handle) -> Self {
        InputQueue(h)
    }

    pub fn into_handle(self) -> Handle {
        self.0
    }

    /// The input queue handle passed at process start.
    pub fn take_startup() -> Option<InputQueue> {
        process::take_startup_handle_of_type(obj::INPUT_QUEUE).map(InputQueue)
    }

    /// Opens an evdev device node directly — how the input owner obtains the queue.
    pub fn open_event(n: u32) -> Result<InputQueue> {
        let mut path = [0u8; 32];
        let base = b"/dev/input/event";
        path[..base.len()].copy_from_slice(base);
        let mut i = base.len();
        let mut d = n;
        let mut digits = [0u8; 10];
        let mut nd = 0usize;
        loop {
            digits[nd] = b'0' + (d % 10) as u8;
            nd += 1;
            d /= 10;
            if d == 0 {
                break;
            }
        }
        while nd > 0 {
            nd -= 1;
            path[i] = digits[nd];
            i += 1;
        }
        path[i] = 0;
        let fd = sys::openat(
            sys::AT_FDCWD,
            &path[..=i],
            sys::open_flags::O_RDONLY | sys::open_flags::O_CLOEXEC,
            0,
        )?;
        // Non-blocking: `read` never blocks in the vibe model.
        let fl = sys::fcntl(fd, sys::fcntl::F_GETFL, 0)?;
        let _ = sys::fcntl(fd, sys::fcntl::F_SETFL, fl | sys::open_flags::O_NONBLOCK);
        let h = crate::handle::register(obj::INPUT_QUEUE, Backing::Fd { fd, aux: 0 })?;
        Ok(InputQueue(h))
    }

    pub fn duplicate(&self, rights: u32) -> Result<InputQueue> {
        self.0.duplicate(rights).map(InputQueue)
    }

    fn fd(&self) -> Result<u64> {
        match backing_of(self.0.raw())? {
            (_, Backing::Fd { fd, .. }) => Ok(fd),
            _ => Err(Error::WRONG_TYPE),
        }
    }

    /// Dequeues up to `out.len()` (at most `READ_MAX`) events; `Ok(0)` when empty.
    pub fn read(&self, out: &mut [InputEvent]) -> Result<usize> {
        let n = out.len().min(READ_MAX);
        if n == 0 {
            return Ok(0);
        }
        let fd = self.fd()?;
        // Raw evdev records: {u64 sec; u64 usec; u16 type; u16 code; i32 value}, 24 bytes —
        // the same size as InputEvent, but a different layout: convert one by one.
        let mut raw = [0u8; 24 * 64];
        let want = n.min(64) * 24;
        let got = match sys::fd_read(fd, &mut raw[..want]) {
            Ok(g) => g,
            Err(Error::SHOULD_WAIT) => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut count = 0usize;
        for i in 0..got / 24 {
            let r = &raw[i * 24..i * 24 + 24];
            let sec = u64::from_ne_bytes(r[0..8].try_into().unwrap());
            let usec = u64::from_ne_bytes(r[8..16].try_into().unwrap());
            let ev_type = u16::from_ne_bytes(r[16..18].try_into().unwrap());
            let code = u16::from_ne_bytes(r[18..20].try_into().unwrap());
            let value = i32::from_ne_bytes(r[20..24].try_into().unwrap());
            out[count] = InputEvent {
                time_ns: sec * 1_000_000_000 + usec * 1_000,
                device: 0,
                kind: KIND_KEYBOARD,
                ev_type,
                code,
                _reserved: 0,
                value,
                raw: value,
            };
            count += 1;
        }
        Ok(count)
    }

    /// Every input device. The kernel exposes a single evdev node today (the keyboard);
    /// enumerate /dev/input/event* anyway so new nodes appear without a change here.
    pub fn devices(&self) -> Result<Vec<InputDeviceInfo>> {
        let mut v = Vec::new();
        for n in 0..4u32 {
            let mut path = alloc::vec![0u8; 32];
            let base = b"/dev/input/event";
            path[..base.len()].copy_from_slice(base);
            path[base.len()] = b'0' + n as u8;
            let probe = sys::openat(
                sys::AT_FDCWD,
                &path[..base.len() + 1],
                sys::open_flags::O_RDONLY | sys::open_flags::O_CLOEXEC,
                0,
            );
            let Ok(fd) = probe else { continue };
            let mut d = InputDeviceInfo::empty();
            d.id = n;
            d.kind = KIND_KEYBOARD as u32;
            // EVIOCGNAME(256) — _IOC(_IOC_READ,'E',0x06,256) on x86_64.
            let mut name = [0u8; 48];
            if sys::ioctl(fd, 0x80004506 + (48 << 16), name.as_mut_ptr() as u64).is_ok() {
                let len = name.iter().position(|&c| c == 0).unwrap_or(48);
                d.name[..len.min(48)].copy_from_slice(&name[..len.min(48)]);
                d.name_len = len.min(48) as u32;
            } else {
                let def = b"rustux-input";
                d.name[..def.len()].copy_from_slice(def);
                d.name_len = def.len() as u32;
            }
            let _ = sys::fd_close(fd);
            v.push(d);
        }
        Ok(v)
    }

    /// Queue depth and overflow statistics — not tracked by evdev; zeroed.
    pub fn info(&self) -> Result<InputQueueInfo> {
        Ok(InputQueueInfo::default())
    }
}

impl AsHandle for InputQueue {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}

/// Modifier keys currently held (feed every event to [`update`](Self::update)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
    pub caps_lock: bool,
}

impl Modifiers {
    /// Tracks modifier keys; returns true if `e` was one.
    pub fn update(&mut self, e: &InputEvent) -> bool {
        if e.ev_type != EV_KEY || e.value == KEY_REPEAT {
            return false;
        }
        let down = e.value == KEY_PRESSED;
        match e.code {
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => self.shift = down,
            KEY_LEFTCTRL | KEY_RIGHTCTRL => self.ctrl = down,
            KEY_LEFTALT | KEY_RIGHTALT => self.alt = down,
            KEY_LEFTMETA | 126 => self.meta = down,
            KEY_CAPSLOCK => {
                if down {
                    self.caps_lock = !self.caps_lock;
                }
            }
            _ => return false,
        }
        true
    }
}

/// US layout: the character a key press produces, if any (letters honour Caps Lock).
pub fn char_for_key(code: u16, m: &Modifiers) -> Option<char> {
    const ROW1: &[u8; 13] = b"1234567890-=\x00"; // codes 2..=13
    const ROW1S: &[u8; 13] = b"!@#$%^&*()_+\x00";
    const ROW2: &[u8; 12] = b"qwertyuiop[]"; // 16..=27
    const ROW2S: &[u8; 12] = b"QWERTYUIOP{}";
    const ROW3: &[u8; 12] = b"asdfghjkl;'`"; // 30..=41
    const ROW3S: &[u8; 12] = b"ASDFGHJKL:\"~";
    const ROW4: &[u8; 11] = b"\\zxcvbnm,./"; // 43..=53
    const ROW4S: &[u8; 11] = b"|ZXCVBNM<>?";
    let pick = |lo: &[u8], up: &[u8], i: usize| -> Option<char> {
        let c = lo[i];
        let letter = c.is_ascii_lowercase();
        let shifted = if letter {
            m.shift ^ m.caps_lock
        } else {
            m.shift
        };
        let b = if shifted { up[i] } else { c };
        (b != 0).then_some(b as char)
    };
    match code {
        2..=13 => pick(ROW1, ROW1S, code as usize - 2),
        16..=27 => pick(ROW2, ROW2S, code as usize - 16),
        30..=41 => pick(ROW3, ROW3S, code as usize - 30),
        43..=53 => pick(ROW4, ROW4S, code as usize - 43),
        KEY_SPACE => Some(' '),
        KEY_TAB => Some('\t'),
        KEY_ENTER => Some('\n'),
        _ => None,
    }
}


/// The raw-syscall shape of [`InputQueue::read`] over a raw evdev fd.
pub fn read_events_fd(fd: u64, out: &mut [InputEvent]) -> Result<usize> {
    let n = out.len().min(READ_MAX);
    if n == 0 {
        return Ok(0);
    }
    let mut raw = [0u8; 24 * 64];
    let want = n.min(64) * 24;
    let got = match sys::fd_read(fd, &mut raw[..want]) {
        Ok(g) => g,
        Err(Error::SHOULD_WAIT) => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut count = 0usize;
    for i in 0..got / 24 {
        let r = &raw[i * 24..i * 24 + 24];
        let sec = u64::from_ne_bytes(r[0..8].try_into().unwrap());
        let usec = u64::from_ne_bytes(r[8..16].try_into().unwrap());
        let ev_type = u16::from_ne_bytes(r[16..18].try_into().unwrap());
        let code = u16::from_ne_bytes(r[18..20].try_into().unwrap());
        let value = i32::from_ne_bytes(r[20..24].try_into().unwrap());
        out[count] = InputEvent {
            time_ns: sec * 1_000_000_000 + usec * 1_000,
            device: 0,
            kind: KIND_KEYBOARD,
            ev_type,
            code,
            _reserved: 0,
            value,
            raw: value,
        };
        count += 1;
    }
    Ok(count)
}
