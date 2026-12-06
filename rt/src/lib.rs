//! `vibe-rt`: the userspace runtime of vibeOS, ported to the Rustux kernel (Linux x86_64
//! syscall ABI). The public API is the vibeOS one — applications compile unchanged — but the
//! internals speak Linux: handles index a per-process table over fds and memory descriptors,
//! channels are `AF_UNIX` seqpacket sockets with `SCM_RIGHTS`, processes are fork/exec with
//! a startup-record memfd, the display is `/dev/fb0` and input is evdev.
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//! vibe_rt::entry!(main);
//!
//! fn main() {
//!     vibe_rt::println!("Hello, RustuxOS!");
//! }
//! ```

#![no_std]

extern crate alloc;

pub use vibe_abi as abi;

pub mod channel;
pub mod cli;
pub mod display;
pub mod env;
pub mod initctl;
pub mod input;
pub mod error;
pub mod fs;
pub mod handle;
pub mod heap;
pub mod io;
pub mod lineedit;
pub mod msg;
pub mod net;
pub mod process;
pub mod random;
pub mod secret;
pub mod session;
pub mod service;
pub mod sysinfo;
pub mod start;
pub mod tls;
pub mod sync;
pub mod sys;
pub mod thread;
pub mod time;
pub mod tty;
pub mod vmo;

pub use error::{Error, Result};
pub use handle::{AsHandle, Handle};
