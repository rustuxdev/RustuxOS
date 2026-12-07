//! Files and directories: a small, `std::fs`-like API.
//!
//! Paths are UTF-8 strings; `.` and `..` are resolved lexically. Relative paths resolve
//! against the process working directory ([`crate::env::current_dir`]). On Linux the kernel
//! filesystems do the work: the initrd image at `/`, tmpfs or ext2/3/4 where mounted —
//! durability, atomic rename and permissions come from the kernel directly, which is the
//! Debian model RustuxOS inherits.
//!
//! ```ignore
//! use vibe_rt::fs::{self, File, OpenOptions, SeekFrom};
//!
//! fs::create_dir_all("/home/user/notes")?;
//! fs::write("/home/user/notes/todo.txt", "buy milk\n")?;
//! let text = fs::read_to_string("/home/user/notes/todo.txt")?;
//! ```

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::error::{Error, Result};
use crate::handle::{AsHandle, Backing, Handle};
use crate::sys;
use crate::vmo::Vmo;

pub use vibe_abi::fs::{KIND_DEVICE, KIND_DIR, KIND_FILE};
pub use vibe_abi::limits::{NAME_MAX, PATH_MAX};

pub mod raw {
    //! Direct filesystem operations (prefer the typed API).
    use super::*;
    use crate::env::absolute as abs;

    pub fn mkdir(path: &str) -> Result<()> {
        super::mkdir_p(&abs(path))
    }
    pub fn unlink(path: &str) -> Result<()> {
        super::unlink_p(&abs(path))
    }
    pub fn rmdir(path: &str) -> Result<()> {
        super::rmdir_p(&abs(path))
    }
    pub fn rename(from: &str, to: &str) -> Result<()> {
        super::rename_p(&abs(from), &abs(to))
    }
    pub fn stat(path: &str) -> Result<Metadata> {
        super::metadata(&abs(path))
    }
}

// ---- path bytes (NUL-terminated for the kernel) ----

fn cpath(path: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(path.len() + 1);
    v.extend_from_slice(path.as_bytes());
    v.push(0);
    v
}

fn cpath_abs(path: &str) -> Vec<u8> {
    let a = crate::env::absolute(path);
    cpath(&a)
}

// ---- Linux struct stat (x86_64) ----

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct LinuxStat {
    dev: u64,
    ino: u64,
    nlink: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    _pad0: u32,
    rdev: u64,
    size: i64,
    blksize: i64,
    blocks: i64,
    atime: i64,
    atime_ns: i64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
    _unused: [i64; 3],
}

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFCHR: u32 = 0o020000;
const S_IFBLK: u32 = 0o060000;
const S_IFLNK: u32 = 0o120000;

fn kind_of(mode: u32) -> u32 {
    match mode & S_IFMT {
        S_IFDIR => KIND_DIR,
        S_IFCHR | S_IFBLK => KIND_DEVICE,
        _ => KIND_FILE, // regular, symlink, fifo, socket: file-like for our users
    }
}

fn stat_to_metadata(s: &LinuxStat) -> Metadata {
    Metadata {
        kind: kind_of(s.mode),
        size: s.size as u64,
        mode: s.mode & 0o7777,
        crtime: 0, // Linux stat has no creation time
        mtime: (s.mtime as u64) * 1_000_000_000 + s.mtime_ns as u64,
        ino: s.ino,
        nlink: s.nlink as u32,
        fs_id: s.dev,
        alloc_bytes: (s.blocks as u64) * 512,
    }
}

fn fstat_fd(fd: u64) -> Result<LinuxStat> {
    let mut st = LinuxStat::default();
    sys::fstat(fd, &mut st as *mut LinuxStat as u64)?;
    Ok(st)
}

fn stat_path(path: &str, follow: bool) -> Result<LinuxStat> {
    let p = cpath_abs(path);
    let mut st = LinuxStat::default();
    let flags = if follow { 0 } else { 0x100 }; // AT_SYMLINK_NOFOLLOW
    sys::newfstatat(
        sys::AT_FDCWD,
        p.as_ptr() as u64,
        &mut st as *mut LinuxStat as u64,
        flags,
    )?;
    Ok(st)
}

// ---- primitive operations ----

pub(crate) fn mkdir_p(abs: &str) -> Result<()> {
    let p = cpath(abs);
    sys::mkdirat(sys::AT_FDCWD, p.as_ptr() as u64, 0o755)
}

pub(crate) fn unlink_p(abs: &str) -> Result<()> {
    let p = cpath(abs);
    sys::unlinkat(sys::AT_FDCWD, p.as_ptr() as u64, 0)
}

pub(crate) fn rmdir_p(abs: &str) -> Result<()> {
    let p = cpath(abs);
    sys::unlinkat(sys::AT_FDCWD, p.as_ptr() as u64, 0x200) // AT_REMOVEDIR
}

pub(crate) fn rename_p(from: &str, to: &str) -> Result<()> {
    let f = cpath(from);
    let t = cpath(to);
    sys::renameat(
        sys::AT_FDCWD,
        f.as_ptr() as u64,
        sys::AT_FDCWD,
        t.as_ptr() as u64,
    )
}

// ---- SeekFrom ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekFrom {
    Start(u64),
    End(i64),
    Current(i64),
}

// ---- Metadata ----

#[derive(Clone, Debug)]
pub struct Metadata {
    pub kind: u32,
    pub size: u64,
    pub mode: u32,
    pub crtime: u64,
    pub mtime: u64,
    pub ino: u64,
    pub nlink: u32,
    pub fs_id: u64,
    pub alloc_bytes: u64,
}

impl Metadata {
    pub fn is_dir(&self) -> bool {
        self.kind == KIND_DIR
    }
    pub fn is_file(&self) -> bool {
        self.kind == KIND_FILE
    }
    pub fn len(&self) -> u64 {
        self.size
    }
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }
    pub fn modified(&self) -> u64 {
        self.mtime
    }
    pub fn created(&self) -> u64 {
        self.crtime
    }
    pub fn read_only(&self) -> bool {
        self.mode & 0o222 == 0
    }
}

// ---- FsStats ----

#[derive(Clone, Debug)]
pub struct FsStats {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub avail_bytes: u64,
    /// Block counts at `block_size` (Linux statfs) — the vibeOS fields, kept for the tests.
    pub total_blocks: u64,
    pub free_blocks: u64,
    pub avail_blocks: u64,
    pub block_size: u64,
    pub read_only: bool,
    /// Filesystem id (Linux `f_fsid`): equal ids are on the same filesystem.
    pub fs_id: u64,
    pub name: String,
}

impl FsStats {
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }
    pub fn free_bytes(&self) -> u64 {
        self.free_bytes
    }
    pub fn avail_bytes(&self) -> u64 {
        self.avail_bytes
    }
    pub fn read_only(&self) -> bool {
        self.read_only
    }
    pub fn has_errors(&self) -> bool {
        false
    }
}

// ---- OpenOptions ----

#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
}

pub use vibe_abi::fs as flags;

impl OpenOptions {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn read(&mut self, v: bool) -> &mut Self {
        self.read = v;
        self
    }
    pub fn write(&mut self, v: bool) -> &mut Self {
        self.write = v;
        self
    }
    pub fn append(&mut self, v: bool) -> &mut Self {
        self.append = v;
        self
    }
    pub fn truncate(&mut self, v: bool) -> &mut Self {
        self.truncate = v;
        self
    }
    pub fn create(&mut self, v: bool) -> &mut Self {
        self.create = v;
        self
    }
    pub fn create_new(&mut self, v: bool) -> &mut Self {
        self.create_new = v;
        self
    }

    fn linux_flags(&self) -> u64 {
        use sys::open_flags as f;
        let mut out = if self.read && self.write {
            f::O_RDWR
        } else if self.write {
            f::O_WRONLY
        } else {
            f::O_RDONLY
        };
        if self.append {
            out |= f::O_APPEND;
        }
        if self.truncate {
            out |= f::O_TRUNC;
        }
        if self.create {
            out |= f::O_CREAT;
        }
        if self.create_new {
            out |= f::O_CREAT | f::O_EXCL;
        }
        out | f::O_CLOEXEC
    }

    /// vibeOS flag-word compatibility: the bits `fs::FLAG_*` userland passes around.
    pub fn flags(&self) -> u32 {
        let mut f = 0;
        if self.read {
            f |= vibe_abi::fs::READ;
        }
        if self.write {
            f |= vibe_abi::fs::WRITE;
        }
        f
    }

    pub fn open(&self, path: &str) -> Result<File> {
        let p = cpath_abs(path);
        let fd = sys::openat(sys::AT_FDCWD, &p, self.linux_flags(), 0o644)?;
        let h = crate::handle::register(vibe_abi::obj::FILE, Backing::Fd { fd, aux: 0 })?;
        Ok(File(h))
    }
}

// ---- File ----

#[derive(Debug)]
pub struct File(Handle);

impl File {
    pub fn open(path: &str) -> Result<File> {
        OpenOptions::new().read(true).open(path)
    }

    pub fn create(path: &str) -> Result<File> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
    }

    pub fn create_new(path: &str) -> Result<File> {
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    pub fn options() -> OpenOptions {
        OpenOptions::new()
    }

    /// Opens with a vibeOS flag word (`fs::FLAG_READ`/`FLAG_WRITE`).
    pub fn open_flags(path: &str, flags: u32) -> Result<File> {
        let mut o = OpenOptions::new();
        if flags & vibe_abi::fs::READ != 0 {
            o.read(true);
        }
        if flags & vibe_abi::fs::WRITE != 0 {
            o.write(true);
        }
        o.open(path)
    }

    pub fn from_handle(h: Handle) -> Self {
        File(h)
    }

    fn fd(&self) -> Result<u64> {
        crate::handle::fd_of(self.0.raw())
    }

    pub fn read(&self, buf: &mut [u8]) -> Result<usize> {
        sys::fd_read(self.fd()?, buf)
    }

    pub fn read_exact(&self, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            match self.read(buf)? {
                0 => return Err(Error::EOF),
                n => buf = &mut buf[n..],
            }
        }
        Ok(())
    }

    pub fn read_to_end(&self, out: &mut Vec<u8>) -> Result<usize> {
        let start = out.len();
        let mut chunk = [0u8; 4096];
        loop {
            match self.read(&mut chunk)? {
                0 => return Ok(out.len() - start),
                n => out.extend_from_slice(&chunk[..n]),
            }
        }
    }

    pub fn read_to_string(&self, out: &mut String) -> Result<usize> {
        let mut bytes = Vec::new();
        let n = self.read_to_end(&mut bytes)?;
        match core::str::from_utf8(&bytes) {
            Ok(s) => {
                out.push_str(s);
                Ok(n)
            }
            Err(_) => Err(Error::INVALID),
        }
    }

    pub fn write(&self, buf: &[u8]) -> Result<usize> {
        sys::fd_write(self.fd()?, buf)
    }

    pub fn write_all(&self, mut buf: &[u8]) -> Result<()> {
        while !buf.is_empty() {
            match self.write(buf)? {
                0 => return Err(Error::IO),
                n => buf = &buf[n..],
            }
        }
        Ok(())
    }

    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<usize> {
        sys::fd_pread(self.fd()?, buf, offset)
    }

    pub fn write_at(&self, buf: &[u8], offset: u64) -> Result<usize> {
        sys::fd_pwrite(self.fd()?, buf, offset)
    }

    pub fn write_all_at(&self, mut buf: &[u8], mut offset: u64) -> Result<()> {
        while !buf.is_empty() {
            match self.write_at(buf, offset)? {
                0 => return Err(Error::IO),
                n => {
                    buf = &buf[n..];
                    offset += n as u64;
                }
            }
        }
        Ok(())
    }

    pub fn seek(&self, pos: SeekFrom) -> Result<u64> {
        let (off, whence) = match pos {
            SeekFrom::Start(n) => (n as i64, 0),
            SeekFrom::End(n) => (n, 2),
            SeekFrom::Current(n) => (n, 1),
        };
        sys::lseek(self.fd()?, off, whence)
    }

    pub fn stream_position(&self) -> Result<u64> {
        self.seek(SeekFrom::Current(0))
    }

    pub fn rewind(&self) -> Result<()> {
        self.seek(SeekFrom::Start(0)).map(|_| ())
    }

    pub fn set_len(&self, size: u64) -> Result<()> {
        sys::ftruncate(self.fd()?, size)
    }

    pub fn sync_all(&self) -> Result<()> {
        sys::fsync(self.fd()?)
    }

    pub fn sync_data(&self) -> Result<()> {
        sys::fdatasync(self.fd()?)
    }

    pub fn metadata(&self) -> Result<Metadata> {
        Ok(stat_to_metadata(&fstat_fd(self.fd()?)?))
    }

    pub fn stat(&self) -> Result<Metadata> {
        self.metadata()
    }

    pub fn set_modified(&self, mtime: u64) -> Result<()> {
        // utimensat with AT_EMPTY_PATH on the fd: times in nanoseconds.
        let times = [
            sys::Timespec { sec: 0, nsec: 0x3fffffff_ffff_ffff }, // UTIME_OMIT-ish sentinel; replaced below
            sys::Timespec {
                sec: (mtime / 1_000_000_000) as i64,
                nsec: (mtime % 1_000_000_000) as i64,
            },
        ];
        let _ = times;
        // utimensat(fd, NULL, times, 0) sets times on the fd itself.
        let ts = [
            sys::Timespec {
                sec: (mtime / 1_000_000_000) as i64,
                nsec: (mtime % 1_000_000_000) as i64,
            },
            sys::Timespec {
                sec: (mtime / 1_000_000_000) as i64,
                nsec: (mtime % 1_000_000_000) as i64,
            },
        ];
        sys::utimensat(self.fd()?, 0, ts.as_ptr() as u64, 0)
    }

    pub fn touch(&self) -> Result<()> {
        sys::utimensat(self.fd()?, 0, 0, 0)
    }

    /// The file as a memory object: contents copied into anonymous memory (read-only use:
    /// fonts, images — the vibeOS file VMO is read-only for our users too).
    pub fn vmo(&self) -> Result<Vmo> {
        let meta = self.metadata()?;
        if meta.kind == KIND_DIR {
            return Err(Error::IS_DIR);
        }
        let size = meta.len() as usize;
        let v = Vmo::create(size.max(1))?;
        if size > 0 {
            let m = v.map(0, size, vibe_abi::vm::WRITE)?;
            // SAFETY: fresh anonymous mapping of `size` bytes.
            let dst = unsafe { core::slice::from_raw_parts_mut(m.as_mut_ptr(), size) };
            let mut off = 0usize;
            while off < size {
                match self.read_at(&mut dst[off..], off as u64)? {
                    0 => break,
                    n => off += n,
                }
            }
        }
        Ok(v)
    }
}

impl AsHandle for File {
    fn as_handle(&self) -> &Handle {
        &self.0
    }
}

impl fmt::Write for File {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_all(s.as_bytes()).map_err(|_| fmt::Error)
    }
}

// ---- convenience functions ----

pub fn read(path: &str) -> Result<Vec<u8>> {
    let f = File::open(path)?;
    let mut out = Vec::new();
    f.read_to_end(&mut out)?;
    Ok(out)
}

pub fn read_to_string(path: &str) -> Result<String> {
    let bytes = read(path)?;
    String::from_utf8(bytes).map_err(|_| Error::INVALID)
}

pub fn write(path: &str, data: impl AsRef<[u8]>) -> Result<()> {
    let f = File::create(path)?;
    f.write_all(data.as_ref())
}

/// Writes `path` atomically: a temporary file in the same directory, synced, renamed over.
pub fn write_atomic(path: &str, data: impl AsRef<[u8]>) -> Result<()> {
    let abs = crate::env::absolute(path);
    let tmp = alloc::format!("{}.tmp{}", abs.as_ref(), crate::process::pid());
    let r = (|| {
        {
            let f = File::create(&tmp)?;
            f.write_all(data.as_ref())?;
            f.sync_all()?;
        }
        rename_p(&tmp, &abs)
    })();
    if r.is_err() {
        let _ = unlink_p(&tmp);
    }
    r
}

pub fn append(path: &str, data: impl AsRef<[u8]>) -> Result<()> {
    let f = OpenOptions::new()
        .write(true)
        .append(true)
        .create(true)
        .open(path)?;
    f.write_all(data.as_ref())
}

pub fn copy(from: &str, to: &str) -> Result<u64> {
    let f = File::open(from)?;
    let t = File::create(to)?;
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        match f.read(&mut buf)? {
            0 => break,
            n => {
                t.write_all(&buf[..n])?;
                total += n as u64;
            }
        }
    }
    Ok(total)
}

pub fn create_dir(path: &str) -> Result<()> {
    let a = crate::env::absolute(path);
    mkdir_p(&a)
}

pub fn create_dir_all(path: &str) -> Result<()> {
    let a = crate::env::absolute(path);
    let mut cur = String::new();
    for part in a.split('/') {
        if part.is_empty() {
            continue;
        }
        cur.push('/');
        cur.push_str(part);
        match mkdir_p(&cur) {
            Ok(()) | Err(Error::ALREADY_EXISTS) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn remove_file(path: &str) -> Result<()> {
    let a = crate::env::absolute(path);
    unlink_p(&a)
}

pub fn remove_dir(path: &str) -> Result<()> {
    let a = crate::env::absolute(path);
    rmdir_p(&a)
}

pub fn remove_dir_all(path: &str) -> Result<()> {
    let a = crate::env::absolute(path);
    for e in read_dir(&a)? {
        let e = e?;
        let p = path::join(&a, &e.name);
        if e.is_dir() {
            remove_dir_all(&p)?;
        } else {
            unlink_p(&p)?;
        }
    }
    rmdir_p(&a)
}

pub fn rename(from: &str, to: &str) -> Result<()> {
    let f = crate::env::absolute(from);
    let t = crate::env::absolute(to);
    rename_p(&f, &t)
}

pub fn metadata(path: &str) -> Result<Metadata> {
    Ok(stat_to_metadata(&stat_path(path, true)?))
}

pub fn stat(path: &str) -> Result<Metadata> {
    metadata(path)
}

pub fn exists(path: &str) -> bool {
    metadata(path).is_ok()
}

/// Linux statfs layout (x86_64), first fields only.
#[repr(C)]
struct LinuxStatFs {
    f_type: i64,
    bsize: i64,
    blocks: u64,
    bfree: u64,
    bavail: u64,
    files: u64,
    ffree: u64,
    fsid: [i32; 2],
    namelen: i64,
    frsize: i64,
    flags: i64,
    _spare: [i64; 4],
}

pub fn statfs(path: &str) -> Result<FsStats> {
    let p = cpath_abs(path);
    let mut st = LinuxStatFs {
        f_type: 0,
        bsize: 0,
        blocks: 0,
        bfree: 0,
        bavail: 0,
        files: 0,
        ffree: 0,
        fsid: [0; 2],
        namelen: 0,
        frsize: 0,
        flags: 0,
        _spare: [0; 4],
    };
    // statfs(2) — syscall 137
    sys::sys(
        137,
        p.as_ptr() as u64,
        &mut st as *mut LinuxStatFs as u64,
        0,
        0,
        0,
        0,
    )?;
    let bs = st.bsize.max(1) as u64;
    Ok(FsStats {
        total_bytes: st.blocks * bs,
        free_bytes: st.bfree * bs,
        avail_bytes: st.bavail * bs,
        total_blocks: st.blocks,
        free_blocks: st.bfree,
        avail_blocks: st.bavail,
        block_size: bs,
        read_only: st.flags & 1 != 0, // ST_RDONLY
        fs_id: (st.fsid[0] as u32 as u64) | ((st.fsid[1] as u32 as u64) << 32),
        name: String::from("linux"),
    })
}

/// sync(2): everything, everywhere.
pub fn sync() -> Result<()> {
    sys::sys(162, 0, 0, 0, 0, 0, 0)?;
    Ok(())
}

/// Maps a file read-only into memory for the process lifetime (fonts and other static data).
pub fn map_static(path: &str) -> Result<&'static [u8]> {
    let f = File::open(path)?;
    let size = f.metadata()?.len() as usize;
    if size == 0 {
        return Ok(&[]);
    }
    // Read into leaked memory rather than mmap: the Rustux kernel has no file-backed
    // mmap for archive files, and the data is small, static and read-only by contract.
    let mut buf = alloc::vec::Vec::with_capacity(size);
    buf.resize(size, 0);
    let mut off = 0usize;
    while off < size {
        match f.read_at(&mut buf[off..], off as u64) {
            Ok(0) => break,
            Ok(n) => off += n,
            Err(e) => return Err(e),
        }
    }
    if off != size {
        return Err(Error::IO);
    }
    // Deliberately leaked: 'static by contract.
    Ok(alloc::vec::Vec::leak(buf))
}

// ---- directories ----

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub kind: u32,
    pub size: u64,
    pub mtime: u64,
}

impl DirEntry {
    pub fn is_dir(&self) -> bool {
        self.kind == KIND_DIR
    }
    pub fn is_file(&self) -> bool {
        self.kind == KIND_FILE
    }
}

pub struct ReadDir {
    file: File,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    base: String,
    // vibeOS semantics: directory listings are sorted by name. The Linux ABI
    // makes no ordering promise, so entries are drained, sorted and replayed.
    sorted: Option<Vec<Result<DirEntry>>>,
}

impl ReadDir {
    pub fn file(&self) -> &File {
        &self.file
    }
}

// linux_dirent64: d_ino u64, d_off i64, d_reclen u16, d_type u8, d_name[]
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_CHR: u8 = 2;
const DT_BLK: u8 = 6;

impl Iterator for ReadDir {
    type Item = Result<DirEntry>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.sorted.is_none() {
            let mut all: Vec<Result<DirEntry>> = Vec::new();
            while let Some(e) = self.next_raw() {
                all.push(e);
            }
            // Errors ride along in entry order at their position — but the
            // names must still come out sorted. Partition: errors first in
            // encounter order (they end iteration upstream anyway), then
            // sorted entries.
            let mut errs = Vec::new();
            let mut oks = Vec::new();
            for e in all {
                match e {
                    Ok(_) => oks.push(e),
                    Err(_) => errs.push(e),
                }
            }
            oks.sort_by(|a, b| {
                let an = a.as_ref().map(|d| d.name.clone()).unwrap_or_default();
                let bn = b.as_ref().map(|d| d.name.clone()).unwrap_or_default();
                an.cmp(&bn)
            });
            errs.extend(oks);
            errs.reverse();
            self.sorted = Some(errs);
        }
        self.sorted.as_mut().and_then(|s| s.pop())
    }
}

impl ReadDir {
    fn next_raw(&mut self) -> Option<Result<DirEntry>> {
        loop {
            if self.pos >= self.end {
                self.buf.resize(4096, 0);
                match sys::getdents64(
                    crate::handle::fd_of(self.file.0.raw()).ok()?,
                    self.buf.as_mut_ptr() as u64,
                    4096,
                ) {
                    Ok(0) => return None,
                    Ok(n) => {
                        self.pos = 0;
                        self.end = n as usize;
                    }
                    Err(e) => return Some(Err(e)),
                }
            }
            if self.pos + 19 > self.end {
                return None;
            }
            // SAFETY: reading the dirent header fields inside the buffer the kernel filled.
            let reclen =
                u16::from_le_bytes([self.buf[self.pos + 16], self.buf[self.pos + 17]]) as usize;
            let dtype = self.buf[self.pos + 18];
            if reclen < 19 || self.pos + reclen > self.end {
                return None;
            }
            let name_start = self.pos + 19;
            let mut name_len = 0usize;
            while name_start + name_len < self.pos + reclen
                && self.buf[name_start + name_len] != 0
            {
                name_len += 1;
            }
            let name =
                String::from_utf8_lossy(&self.buf[name_start..name_start + name_len]).into_owned();
            self.pos += reclen;
            if name == "." || name == ".." {
                continue;
            }
            let kind = match dtype {
                DT_DIR => KIND_DIR,
                DT_REG => KIND_FILE,
                DT_CHR | DT_BLK => KIND_DEVICE,
                _ => {
                    // unknown types: stat it
                    let p = path::join(&self.base, &name);
                    metadata(&p).map(|m| m.kind).unwrap_or(KIND_FILE)
                }
            };
            let size = {
                let p = path::join(&self.base, &name);
                metadata(&p).map(|m| m.size).unwrap_or(0)
            };
            // getdents64 carries no timestamps — stat the entry for its mtime
            // (failure is not fatal: a disappearing entry just shows 0).
            let mut full = alloc::string::String::from(&*self.base);
            if !full.ends_with('/') {
                full.push('/');
            }
            full.push_str(&name);
            let mtime = stat_path(&full, true).map(|s| (s.mtime as u64) * 1_000_000_000 + s.mtime_ns as u64).unwrap_or(0);
            return Some(Ok(DirEntry { name, kind, size, mtime }));
        }
    }
}

pub fn read_dir(path: &str) -> Result<ReadDir> {
    let a = crate::env::absolute(path);
    let p = cpath(&a);
    let fd = sys::openat(
        sys::AT_FDCWD,
        &p,
        sys::open_flags::O_RDONLY | sys::open_flags::O_DIRECTORY | sys::open_flags::O_CLOEXEC,
        0,
    )?;
    let h = crate::handle::register(vibe_abi::obj::FILE, Backing::Fd { fd, aux: 0 })?;
    Ok(ReadDir {
        file: File(h),
        buf: Vec::new(),
        pos: 0,
        end: 0,
        base: a.into_owned(),
        sorted: None,
    })
}

// ---- BufReader ----

pub struct BufReader {
    file: File,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
}

impl BufReader {
    pub fn new(file: File) -> Self {
        Self::with_capacity(4096, file)
    }
    pub fn with_capacity(cap: usize, file: File) -> Self {
        Self {
            file,
            buf: alloc::vec![0; cap.max(1)],
            pos: 0,
            len: 0,
        }
    }
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        if self.pos >= self.len {
            self.len = self.file.read(&mut self.buf)?;
            self.pos = 0;
            if self.len == 0 {
                return Ok(0);
            }
        }
        let n = out.len().min(self.len - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
    /// Reads one line (without the newline); `Ok(0)` with an empty line at end of file.
    pub fn read_line(&mut self, out: &mut String) -> Result<usize> {
        let mut n = 0usize;
        loop {
            if self.pos >= self.len {
                self.len = self.file.read(&mut self.buf)?;
                self.pos = 0;
                if self.len == 0 {
                    return Ok(n);
                }
            }
            let mut i = self.pos;
            let mut hit = false;
            while i < self.len {
                if self.buf[i] == b'\n' {
                    hit = true;
                    break;
                }
                i += 1;
            }
            let chunk = &self.buf[self.pos..i];
            n += chunk.len();
            if let Ok(s) = core::str::from_utf8(chunk) {
                out.push_str(s);
            }
            self.pos = i + if hit { 1 } else { 0 };
            if hit {
                return Ok(n);
            }
            if i >= self.len {
                continue;
            }
        }
    }

    /// The lines of the file as an iterator of `String`s.
    pub fn lines(self) -> Lines {
        Lines { reader: self }
    }
}

/// An iterator over the lines of a `BufReader` (without the newlines).
pub struct Lines {
    reader: BufReader,
}

impl Iterator for Lines {
    type Item = Result<String>;
    fn next(&mut self) -> Option<Result<String>> {
        let mut s = String::new();
        match self.reader.read_line(&mut s) {
            Ok(0) if s.is_empty() => None,
            Ok(_) => Some(Ok(s)),
            Err(e) => Some(Err(e)),
        }
    }
}

// ---- path helpers ----

pub mod path {
    use alloc::string::String;
    use alloc::vec::Vec;

    /// `dir` + `/` + `name` (no doubled slash).
    pub fn join(dir: &str, name: &str) -> String {
        let mut s = String::from(dir.trim_end_matches('/'));
        s.push('/');
        s.push_str(name.trim_start_matches('/'));
        s
    }

    /// The parent directory (`None` for `/`).
    pub fn parent(path: &str) -> Option<&str> {
        let t = path.trim_end_matches('/');
        if t.is_empty() {
            return None;
        }
        match t.rfind('/') {
            Some(0) => Some("/"),
            Some(i) => Some(&t[..i]),
            None => None,
        }
    }

    /// The last component (`""` for `/`).
    pub fn file_name(path: &str) -> &str {
        let t = path.trim_end_matches('/');
        t.rsplit('/').next().unwrap_or("")
    }

    /// Resolves `rel` against the absolute directory `cwd` (`.`/`..` handled, result
    /// normalised). An absolute `rel` ignores `cwd`.
    pub fn resolve(cwd: &str, rel: &str) -> String {
        let mut parts: Vec<&str> = Vec::new();
        let full = if rel.starts_with('/') { [rel, ""] } else { [cwd, rel] };
        for c in full.iter().flat_map(|p| p.split('/')) {
            match c {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                c => parts.push(c),
            }
        }
        let mut s = String::new();
        for p in &parts {
            s.push('/');
            s.push_str(p);
        }
        if s.is_empty() {
            s.push('/');
        }
        s
    }
}


// ---- BufWriter (ported from upstream fs.rs; BufReader already exists above) ----

/// Buffered writing: small writes are collected and written in large chunks. Flushed on
/// drop (errors then are lost: call [`BufWriter::flush`] to see them).
pub struct BufWriter {
    file: Option<File>,
    buf: Vec<u8>,
    cap: usize,
}

impl BufWriter {
    pub fn new(file: File) -> Self {
        Self::with_capacity(64 * 1024, file)
    }
    pub fn with_capacity(cap: usize, file: File) -> Self {
        Self {
            file: Some(file),
            buf: Vec::with_capacity(cap),
            cap: cap.max(16),
        }
    }
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        if self.buf.len() + data.len() > self.cap {
            self.flush()?;
        }
        if data.len() >= self.cap {
            return self.file.as_ref().ok_or(Error::BAD_STATE)?.write_all(data);
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }
    pub fn flush(&mut self) -> Result<()> {
        if !self.buf.is_empty() {
            let r = self.file.as_ref().ok_or(Error::BAD_STATE)?.write_all(&self.buf);
            self.buf.clear();
            r?;
        }
        Ok(())
    }
    /// Flushes and returns the file.
    pub fn into_inner(mut self) -> Result<File> {
        self.flush()?;
        self.file.take().ok_or(Error::BAD_STATE)
    }
}

impl fmt::Write for BufWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write(s.as_bytes()).map_err(|_| fmt::Error)
    }
}

impl Drop for BufWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}
