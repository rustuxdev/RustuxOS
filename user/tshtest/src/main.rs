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


/// In-process channel fragmentation probe: verifies the RECORD_CAP wire
/// fragmentation byte-exactly, isolating rt-channel behavior from spawn/sh.
fn chanprobe() {
    use vibe_rt::channel::Channel;
    let (w, r) = match Channel::create() {
        Ok(p) => p,
        Err(e) => {
            println!("chanprobe: create {:?}", e);
            return;
        }
    };
    let mut hs: alloc::vec::Vec<vibe_rt::Handle> = alloc::vec::Vec::new();
    let mut buf: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    let mut hh: alloc::vec::Vec<vibe_rt::Handle> = alloc::vec::Vec::new();
    // 0. raw sendmsg size bisect — the kernel's actual seqpacket record cap,
    // draining the ring between tries so free space is constant.
    if let Ok(fd) = vibe_rt::handle::fd_of(w.as_handle().raw()) {
        if let Ok(rfd) = vibe_rt::handle::fd_of(r.as_handle().raw()) {
            let payload = alloc::vec![0x11u8; 4200];
            let mut drain = [0u8; 4200];
            for size in [256usize, 1024, 2036, 2048, 3000, 4094] {
                let r = vibe_rt::sys::sendmsg_slice(fd, &payload[..size]);
                // drain whatever landed so the next try sees an empty ring
                loop {
                    match vibe_rt::sys::recvmsg_slice(rfd, &mut drain) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => continue,
                    }
                }
                println!("chanprobe: raw sendmsg {} -> {:?}", size, r.map_err(|e| e.0));
            }
        }
    }
    // 1. single-record small message
    let small = alloc::vec![0x5au8; 100];
    let wr = w.write(&small, &mut hs);
    let rd = r.read(&mut buf, &mut hh);
    println!(
        "chanprobe: small wr={:?} rd={:?} len={} ok={}",
        wr.err(),
        rd.err(),
        buf.len(),
        buf == small
    );
    // 2. boundary: wire exactly one record (payload 2036 + hdr 12 = 2048)
    let edge = alloc::vec![0x6bu8; 2036];
    let wr = w.write(&edge, &mut hs);
    buf.clear();
    let rd = r.read(&mut buf, &mut hh);
    println!(
        "chanprobe: edge wr={:?} rd={:?} len={} ok={}",
        wr.err(),
        rd.err(),
        buf.len(),
        buf == edge
    );
    // 3. two-fragment message (3000 bytes -> wire 3012 -> 2048 + 964)
    let two = alloc::vec![0x7cu8; 3000];
    let wr = w.write(&two, &mut hs);
    buf.clear();
    let rd = r.read(&mut buf, &mut hh);
    println!(
        "chanprobe: two-frag wr={:?} rd={:?} len={} ok={}",
        wr.err(),
        rd.err(),
        buf.len(),
        buf == two
    );
    // 4. big 64KiB message: far beyond the 4KiB ring — writer must block for
    // ring space, so write from a thread and read here.
    let big: alloc::vec::Vec<u8> = (0..16384u32).map(|i| (i % 251) as u8).collect();
    let biglen = big.len();
    let t = vibe_rt::thread::spawn(move || {
        let mut hs: alloc::vec::Vec<vibe_rt::Handle> = alloc::vec::Vec::new();
        w.write_blocking(&big, &mut hs)
    });
    buf.clear();
    // read is nonblocking: retry SHOULD_WAIT while the writer thread blocks
    // for ring space — but bounded: a writer that dies must not hang the boot.
    let mut tries = 0u32;
    let rd = loop {
        match r.read(&mut buf, &mut hh) {
            Err(vibe_rt::Error::SHOULD_WAIT) => {
                tries += 1;
                if tries > 200_000 {
                    break Err(vibe_rt::Error::SHOULD_WAIT);
                }
                continue;
            }
            x => break x,
        }
    };
    let mut same = buf.len() == biglen;
    if same {
        for (i, &b) in buf.iter().enumerate() {
            if b != (i % 251) as u8 {
                same = false;
                println!("chanprobe: big mismatch at {}", i);
                break;
            }
        }
    }
    println!(
        "chanprobe: big rd={:?} len={} ok={}",
        rd.err(),
        buf.len(),
        same
    );
    if let Ok(t) = t {
        match t.join() {
            Ok(v) => println!("chanprobe: big writer joined -> {:?}", v.map_err(|e| e)),
            Err(e) => println!("chanprobe: big writer join {:?}", e),
        }
    } else {
        println!("chanprobe: big writer spawn failed");
    }
    // 5. two back-to-back fragmented messages — message-boundary handling:
    // wc-class readers consume one message per read; boundaries must survive.
    {
        let m1: alloc::vec::Vec<u8> = (0..9000u32).map(|i| (i % 253) as u8).collect();
        let m2: alloc::vec::Vec<u8> = (0..7000u32).map(|i| (i % 241) as u8).collect();
        let w2raw = {
            let (w2, r2) = match Channel::create() {
                Ok(p) => p,
                Err(_) => {
                    println!("chanprobe: two-msg create failed");
                    return;
                }
            };
            let m1c = m1.clone();
            let m2c = m2.clone();
            let t2 = vibe_rt::thread::spawn(move || {
                let mut hs: alloc::vec::Vec<vibe_rt::Handle> = alloc::vec::Vec::new();
                let r1 = w2.write_blocking(&m1c, &mut hs);
                let r2r = w2.write_blocking(&m2c, &mut hs);
                (r1, r2r)
            });
            let mut got1 = alloc::vec::Vec::new();
            let mut got2 = alloc::vec::Vec::new();
            let mut tries = 0u32;
            let rd1 = loop {
                match r2.read(&mut got1, &mut hh) {
                    Err(vibe_rt::Error::SHOULD_WAIT) => {
                        tries += 1;
                        if tries > 200_000 {
                            break Err(vibe_rt::Error::SHOULD_WAIT);
                        }
                        vibe_rt::sys::nanosleep(1_000_000);
                    }
                    x => break x,
                }
            };
            let mut tries = 0u32;
            let rd2 = loop {
                match r2.read(&mut got2, &mut hh) {
                    Err(vibe_rt::Error::SHOULD_WAIT) => {
                        tries += 1;
                        if tries > 200_000 {
                            break Err(vibe_rt::Error::SHOULD_WAIT);
                        }
                        vibe_rt::sys::nanosleep(1_000_000);
                    }
                    x => break x,
                }
            };
            let ok1 = got1 == m1;
            let ok2 = got2 == m2;
            println!(
                "chanprobe: two-msg rd1={} len1={} ok1={} rd2={} len2={} ok2={}",
                rd1.is_ok(),
                got1.len(),
                ok1,
                rd2.is_ok(),
                got2.len(),
                ok2
            );
            if let Ok(t) = t2 {
                let _ = t.join();
            }
        };
    }
    // 6. fine scale bisect in-process, thread-isolated: writer AND reader both
    // in threads, main polls try_join — a permanently stuck pair leaks instead
    // of hanging the boot, so every size reports.
    for kb in [33usize, 34, 35, 36, 38, 40, 48] {
        let len = kb * 1024;
        let big: alloc::vec::Vec<u8> = (0..len as u32).map(|i| (i % 249) as u8).collect();
        let (w, r) = match Channel::create() {
            Ok(p) => p,
            Err(_) => {
                println!("chanprobe: bisect{} create failed", kb);
                continue;
            }
        };
        let bc = big.clone();
        let wt = vibe_rt::thread::spawn(move || {
            let mut hs: alloc::vec::Vec<vibe_rt::Handle> = alloc::vec::Vec::new();
            w.write_blocking(&bc, &mut hs).map_err(|e| e)
        });
        let rt = vibe_rt::thread::spawn(move || {
            let mut got: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
            let mut hh2: alloc::vec::Vec<vibe_rt::Handle> = alloc::vec::Vec::new();
            loop {
                match r.read(&mut got, &mut hh2) {
                    Err(vibe_rt::Error::SHOULD_WAIT) => vibe_rt::sys::nanosleep(1_000_000),
                    x => return (x.is_ok(), got),
                }
            }
        });
        // Poll the reader for exit for up to ~30s; an exited thread joins fast.
        let mut outcome = None;
        for _ in 0..30_000u32 {
            let exited = match &rt {
                Ok(t) => t
                    .info()
                    .map(|i| i.state == 4)
                    .unwrap_or(false),
                Err(_) => true,
            };
            if exited {
                break;
            }
            vibe_rt::sys::nanosleep(1_000_000);
        }
        let exited = match &rt {
            Ok(t) => t
                .info()
                .map(|i| i.state == 4)
                .unwrap_or(false),
            Err(_) => false,
        };
        if exited {
            if let Ok(t) = rt {
                outcome = t.join().ok();
            }
        }
        match outcome {
            Some((rdok, got)) => {
                let ok = got == big;
                println!(
                    "chanprobe: bisect{} rd={} len={} ok={}",
                    kb,
                    rdok,
                    got.len(),
                    ok
                );
            }
            None => println!("chanprobe: bisect{} STUCK (reader never finished)", kb),
        }
        // Leak whatever is still stuck — probes only, never join a stuck thread.
        let _ = wt;
    }
    println!("chanprobe: done");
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
    // nanosleep sanity: the channel retry loops depend on it actually sleeping.
    {
        let t0 = vibe_rt::time::Instant::now();
        vibe_rt::sys::nanosleep(50_000_000);
        let dt = t0.elapsed().as_millis();
        println!("tshtest: nanosleep 50ms -> {} ms", dt);
    }
    // Pipe size ladder: where does a large stream break?
    for (name, kb) in [
        ("k8", 8usize),
        ("k32", 32),
        ("k40", 40),
        ("k64", 64),
        ("k65", 65),
        ("k100", 100),
        ("k300", 300),
    ] {
        let p = alloc::format!("/tmp/f{}", name);
        let data = alloc::vec![0x61u8; kb * 1024];
        match vibe_rt::fs::write(&p, &data) {
            Ok(_) => println!("tshtest: ladder {} ({} KiB) written", name, kb),
            Err(e) => println!("tshtest: ladder {} write {:?}", name, e),
        }
    }
    chanprobe();
    let input = console_handle(0);
    let output = console_handle(1);
    let mut fails = 0;
    let cases: [&str; 19] = [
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
        "cat /tmp/fk8 | wc -c",
        "cat /tmp/fk32 | wc -c",
        "cat /tmp/fk40 | wc -c",
        "cat /tmp/fk64 | wc -c",
        "cat /tmp/fk65 | wc -c",
        "cat /tmp/fk100 | wc -c",
        "cat /tmp/fk300 | wc -c",
        "cat /bin/init | wc -c",
        "wc -c /bin/init",
        "gzip -c /tmp/fk64 | zcat | wc -c",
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
