//! tshtest: serial-console test init — runs shell pipelines through the session
//! machinery and prints the results on the serial console. Packed as /init by
//! `cargo xtask image --test-init` to verify sh/spawn/pipelines without the GUI
//! (the compositor's long runs currently hit a parallel-kernel WIP panic).

#![no_std]
#![no_main]

extern crate alloc;

use vibe_rt::handle::AsHandle;
use vibe_rt::{println, process};

vibe_rt::entry!(main);

fn console_handle(fd: u64) -> vibe_rt::Handle {
    vibe_rt::handle::register_fd_public(fd).expect("register console fd")
}

fn run(cmd: &str, input: &vibe_rt::Handle, output: &vibe_rt::Handle) -> i32 {
    let c = process::Command::new("/bin/sh")
        .arg("-c")
        .arg(cmd)
        .handle_ref(input)
        .handle_ref(output);
    match c.spawn() {
        Ok(p) => match p.wait() {
            Ok(code) => code as i32,
            Err(e) => {
                println!("tshtest: wait {}: {:?}", cmd, e);
                -1
            }
        },
        Err(e) => {
            println!("tshtest: spawn {}: {:?}", cmd, e);
            -1
        }
    }
}

fn kprobe() {
    // Bracket each compositor-style syscall group; the panic point names the culprit
    // for the kernel team.
    println!("kprobe: fb0 open");
    let fb = vibe_rt::sys::openat(vibe_rt::sys::AT_FDCWD, b"/dev/fb0\0", 0, 0);
    println!("kprobe: fb0 -> {:?}", fb.is_ok());
    if let Ok(f) = fb {
        println!("kprobe: fb0 lseek+write");
        let _ = vibe_rt::sys::lseek(f, 0, 0);
        let buf = [0u8; 64];
        let _ = vibe_rt::sys::fd_write(f, &buf);
        println!("kprobe: fb0 write ok");
    }
    println!("kprobe: evdev open");
    let ev = vibe_rt::sys::openat(vibe_rt::sys::AT_FDCWD, b"/dev/input/event0\0", 0o4000, 0);
    println!("kprobe: evdev -> {:?}", ev.is_ok());
    if let Ok(e) = ev {
        let mut b = [0u8; 16];
        let _ = vibe_rt::sys::fd_read(e, &mut b);
        println!("kprobe: evdev read attempted");
    }
    println!("kprobe: timerfd");
    let t = vibe_rt::sysinfo::Timer::create();
    println!("kprobe: timerfd -> {:?}", t.is_ok());
    if let Ok(t) = &t {
        let _ = t.set(Some(vibe_rt::time::Instant::after(vibe_rt::time::Duration::from_millis(10))));
        println!("kprobe: timerfd armed");
        let mut sink = [0u8; 8];
        let traw = t.as_handle().raw();
        if let Ok(fd) = vibe_rt::handle::fd_of(traw) {
            let _ = vibe_rt::sys::fd_read(fd, &mut sink);
        }
        println!("kprobe: timerfd drained");
    }
    println!("kprobe: socketpair");
    let pair = vibe_rt::channel::Channel::create();
    println!("kprobe: socketpair -> {:?}", pair.is_ok());
    if let Ok((a, b)) = pair {
        println!("kprobe: scm_rights send");
        if let Ok(h2) = vibe_rt::handle::register_fd_public(1) {
            let mut hs = alloc::vec![h2];
            let _ = a.write(b"x", &mut hs);
            println!("kprobe: scm_rights sent");
            let mut buf = alloc::vec![0u8; 64];
            let mut rh = alloc::vec::Vec::new();
            let _ = b.read(&mut buf, &mut rh);
            println!("kprobe: scm_rights recv ok ({} handles)", rh.len());
        }
    }
    println!("kprobe: listener");
    let l = vibe_rt::service::register("kprobe");
    println!("kprobe: listener -> {:?}", l.is_ok());
    drop(l);
    println!("kprobe: proc reads");
    for f in ["/proc/meminfo\0", "/proc/uptime\0", "/proc/stat\0"] {
        let mut buf = [0u8; 4096];
        match vibe_rt::sys::openat(vibe_rt::sys::AT_FDCWD, f.as_bytes(), 0, 0) {
            Ok(fd) => {
                let n = vibe_rt::sys::fd_read(fd, &mut buf).unwrap_or(0);
                println!("kprobe: {} -> {} bytes", &f[..f.len() - 1], n);
                let _ = vibe_rt::sys::fd_close(fd);
            }
            Err(e) => println!("kprobe: {} -> {:?}", &f[..f.len() - 1], e),
        }
    }
    println!("kprobe: big fb writes x20 (frame loop)");
    if let Ok(f) = vibe_rt::sys::openat(vibe_rt::sys::AT_FDCWD, b"/dev/fb0\0", 0, 0) {
        let big = alloc::vec![0x40u8; 1 << 20];
        for i in 0..20 {
            let _ = vibe_rt::sys::lseek(f, 0, 0);
            let _ = vibe_rt::sys::fd_write(f, &big);
            if i % 5 == 4 {
                println!("kprobe: frame {}", i + 1);
            }
        }
        let _ = vibe_rt::sys::fd_close(f);
    }
    println!("kprobe: vmo mmap + process_vm_readv");
    match vibe_rt::vmo::Vmo::create(1 << 22) {
        Ok(v) => {
            println!("kprobe: vmo created");
            match v.map(0, 1 << 22, vibe_rt::vmo::READ | vibe_rt::vmo::WRITE) {
                Ok(m) => {
                    println!("kprobe: vmo mapped");
                    drop(m);
                    println!("kprobe: vmo unmapped");
                }
                Err(e) => println!("kprobe: vmo map err {:?}", e),
            }
            let _ = v;
        }
        Err(e) => println!("kprobe: vmo create err {:?}", e),
    }
    println!("kprobe: fork+vm_readv");
    let mut probe = alloc::vec![7u8; 4096];
    probe[0] = 0x55;
    match vibe_rt::sys::fork() {
        Ok(0) => {
            // Child: park briefly so the parent can read its memory, then exit.
            vibe_rt::sys::nanosleep(200_000_000);
            vibe_rt::sys::exit(0);
        }
        Ok(pid) => {
            let mut out = [0u8; 8];
            let n = vibe_rt::sys::process_vm_readv(
                pid,
                out.as_mut_ptr() as u64,
                1,
                probe.as_ptr() as u64,
                1,
            );
            println!("kprobe: vm_readv -> {:?} ({:02x?})", n, &out[..4]);
            let _ = vibe_rt::sys::wait4(pid, 0, 0, 0);
        }
        Err(e) => println!("kprobe: fork err {:?}", e),
    }
    println!("kprobe: done");
}

fn main() -> i32 {
    println!("tshtest: alive");
    // Writable scratch, same as init does in the desktop boot: mkdir the
    // vdir first (the mount target must exist), then mount over it.
    let mk = vibe_rt::fs::raw::mkdir("/tmp");
    println!("tshtest: mkdir /tmp -> {:?}", mk);
    let mr = vibe_rt::sys::mount(
        b"tmpfs\0".as_ptr() as u64,
        b"/tmp\0".as_ptr() as u64,
        b"tmpfs\0".as_ptr() as u64,
        0,
        0,
    );
    println!("tshtest: mount /tmp -> {:?}", mr.map_err(|e| e.0));
    // /data is vibeOS's persistent volume; in the port it is a tmpfs (no
    // persistent disk yet — Phase 6), enough for tests and shell scratch.
    let _ = vibe_rt::fs::raw::mkdir("/data");
    let dr = vibe_rt::sys::mount(
        b"tmpfs\0".as_ptr() as u64,
        b"/data\0".as_ptr() as u64,
        b"tmpfs\0".as_ptr() as u64,
        0,
        0,
    );
    println!("tshtest: mount /data -> {:?}", dr.map_err(|e| e.0));
    if vibe_rt::fs::read_to_string("/etc/kprobe").is_ok() {
        kprobe();
    }
    let input = console_handle(0);
    let output = console_handle(1);
    let mut fails = 0;
    let cases: [&str; 11] = [
        "seq 1 5 | tail -2",
        "echo Hello World | tr a-z A-Z | wc -c",
        "ls /bin | head -3",
        "gzip -c /etc/hosts | zcat | wc -c",
        "printf 'b\\nc\\na\\n' | sort | head -1",
        "grep -c bin /etc/apps.conf",
        "echo ttmpf > /tmp/tshx && cat /tmp/tshx | tr a-z A-Z",
        "wc -c < /etc/hosts",
        // Pipe-integrity probes for the channel fragmentation (records cap at 4094
        // framed bytes kernel-side): large streams must survive pipes byte-exact.
        // /bin/init is a few hundred KiB — many fragments.
        "cat /bin/init | wc -c",
        "wc -c /bin/init",
        "gzip -c /bin/init | zcat | wc -c",
    ];
    for c in cases {
        let code = run(c, &input, &output);
        println!("tshtest: [{}] -> {}", c, code);
        if code != 0 {
            fails += 1;
        }
    }
    println!("tshtest: done fails={}", fails);
    // The ported vibeOS suite: runs whatever is portable in this environment (no display,
    // no /data, no network beyond loopback — those tests skip or fail individually).
    println!("tshtest: running /bin/tests");
    // PORT: the module sweep is a kernel-panic workaround — AF_UNIX sockets panic
    // the post-BKL kernel, and a kernel panic kills the whole VM, so only
    // socket-free modules run, ordered by confidence. Revert to a bare
    // /bin/tests once the kernel lands the fd-table fix.
    // One module per boot when /etc/utest-module names one (the harness reboots
    // per module): cross-module state in this kernel is unreliable — a crypto run
    // after mem:: stalls, mem-only and crypto-only boots both pass clean.
    const ALL: &[&str] = &["mem::", "crypto::", "text::", "archive::", "fs::", "term::", "basic::", "sched::"];
    let mut sel: &[&str] = ALL;
    let mut one: [&str; 1] = [""];
    if let Ok(m) = vibe_rt::fs::read_to_string("/etc/utest-module") {
        // one-shot test binary: leaking the selector keeps it 'static, which is fine here
        let m: &'static str = alloc::string::String::from(m.trim()).leak();
        if m != "all" && !m.is_empty() {
            one = [m];
            sel = &one;
        }
    }
    // Thread probe: random_threads-style hangs were seen in the sweep — is it
    // join itself? Prints thread-probe lines before the module run.
    // eventfd probe: write 8 bytes then ppoll — isolates kernel eventfd+poll
    // from the join machinery (which hangs: body runs, join never returns).
    match vibe_rt::sys::eventfd(0, 0) {
        Ok(efd) => {
            let one: u64 = 1;
            let buf = unsafe { core::slice::from_raw_parts(&one as *const u64 as *const u8, 8) };
            let w = vibe_rt::sys::fd_write(efd, buf);
            println!("tshtest: efd write -> {:?}", w);
            let rb = vibe_rt::sys::fd_read(efd, &mut [0u8; 8]);
            println!("tshtest: efd read-after-write -> {:?}", rb);
            let _ = vibe_rt::sys::fd_close(efd);
        }
        Err(e) => println!("tshtest: eventfd create err {:?}", e),
    }
    println!("tshtest: thread probe spawn");
    let tr = vibe_rt::thread::spawn(|| {
        println!("tshtest: thread probe body ran");
        7u64
    });
    match tr {
        Ok(j) => {
            println!("tshtest: thread probe joining");
            match j.join() {
                Ok(v) => println!("tshtest: thread probe joined -> {}", v),
                Err(e) => println!("tshtest: thread probe join err {:?}", e),
            }
        }
        Err(e) => println!("tshtest: thread probe spawn err {:?}", e),
    }
    let mods = sel;
    let mut tfails = 0;
    for &m in mods {
        // no format! in this no_std binary — fixed-size command buffer
        let mut cmd = [0u8; 32];
        let c = b"/bin/tests ";
        cmd[..c.len()].copy_from_slice(c);
        cmd[c.len()..c.len() + m.len()].copy_from_slice(m.as_bytes());
        let cmd = core::str::from_utf8(&cmd[..c.len() + m.len()]).unwrap();
        let code = run(cmd, &input, &output);
        println!("tshtest: {} -> {}", m, code);
        if code != 0 {
            tfails += 1;
        }
    }
    println!("tshtest: module sweep done, failing modules: {}", tfails);
    if fails > 0 { 1 } else { 0 }
}
