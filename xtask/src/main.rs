//! xtask: build, image packing and QEMU runs for RustuxOS.
//!
//! ```text
//! cargo xtask build     build the userland for x86_64-unknown-none
//! cargo xtask image     build + pack the initrd (cpio) and the ESP disk image
//! cargo xtask run       build + image + boot in QEMU (serial on stdio)
//! cargo xtask test      run, expecting the boot marker in the serial output
//! ```
//!
//! The kernel comes from the Rustux checkout (RUSTUX env var, default
//! ~/linux-rust): either its prebuilt release kernel.efi or a fresh `make` there.

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap()
}

fn rustux() -> PathBuf {
    env::var("RUSTUX").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/home/zorin/linux-rust"))
}

fn target_dir() -> PathBuf {
    root().join("target/x86_64-unknown-none/release")
}

fn out_dir() -> PathBuf {
    root().join("target/image")
}

fn run_cmd(c: &mut Command) -> ExitStatus {
    eprintln!("+ {:?}", c);
    c.status().expect("spawn failed")
}

fn die(msg: &str) -> ! {
    eprintln!("xtask: {msg}");
    std::process::exit(1)
}

/// Programs installed into the image as /bin/<name> (and /init).
fn userland_bins() -> Vec<&'static str> {
        vec![
        // Desktop + shell.
        "about", "widgets", "calc", "files", "editor", "monitor", "settings",
        "terminal", "sh",
        // Text tools.
        "grep", "head", "tail", "wc", "find", "env", "true", "false", "sort",
        "uniq", "cut", "tr", "sed", "diff", "patch", "cksum",
        // Archives.
        "gzip", "gunzip", "zcat", "tar", "unzip",
        // Network tools.
        "curl", "wget", "nc", "ifconfig", "host", "ping", "web",
        // The rest of the upstream userland.
        "agent", "sshd", "tests", "gfxdemo",
        // Spikes.
        "hello", "hprobe",
    ]  // compositor is packed as /bin/compositor; init (or tshtest) as /init
}

fn build() {
    let bins = userland_bins();
    let mut args = vec!["build", "--release", "--target", "x86_64-unknown-none"];
    for b in &bins {
        args.push("-p");
        args.push(b);
    }
    args.push("-p");
    args.push("compositor");
    args.push("-p");
    args.push("tshtest");
    args.push("-p");
    args.push("init");
    let st = run_cmd(Command::new("cargo").args(&args).current_dir(root()));
    if !st.success() {
        die("userland build failed");
    }
}

/// Writes a newc cpio archive of `entries` (name -> bytes) to `out`.
fn write_cpio(out: &Path, entries: &[(String, Vec<u8>)], links: &[(String, String)]) {
    let mut buf: Vec<u8> = Vec::new();
    let mut ino: u32 = 1;
    fn hdr(buf: &mut Vec<u8>, ino: u32, mode: u32, size: u32, name: &str) {
        // newc fields: ino, mode, uid, gid, nlink, mtime, filesize,
        // devmajor, devminor, rdevmajor, rdevminor, namesize, check
        let fields = [
            ino, mode, 0, 0, 1, 0, size, 0, 1, 0, 0, (name.len() + 1) as u32, 0,
        ];
        // magic + 13 fields, 8 hex digits each
        let mut h = String::from("070701");
        for f in fields {
            h.push_str(&format!("{:08x}", f));
        }
        buf.extend_from_slice(h.as_bytes());
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        // pad to 4 from the start of the header (110 bytes + name)
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
    }
    for (name, data) in entries {
        let mode = if name == "init"
            || name.starts_with("bin/")
            || name.starts_with("sbin/")
            || name.starts_with("usr/bin/")
            || name.starts_with("usr/sbin/")
            || name.starts_with("usr/lib/apt/methods/")
            || name.starts_with("lib64/")
        {
            0o100755
        } else {
            0o100644
        };
        hdr(&mut buf, ino, mode, data.len() as u32, name);
        ino += 1;
        buf.extend_from_slice(data);
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
    }
    // Symlink entries (busybox multicall applets): the kernel's initrd
    // loader follows S_IFLNK like its mkinitrd's `link:` records.
    for (name, target) in links {
        hdr(&mut buf, ino, 0o120777, target.len() as u32, name);
        ino += 1;
        buf.extend_from_slice(target.as_bytes());
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
    }
    hdr(&mut buf, 0, 0, 0, "TRAILER!!!");
    while buf.len() % 512 != 0 {
        buf.push(0);
    }
    fs::write(out, &buf).expect("write initrd");
}

fn kernel_efi() -> PathBuf {
    let k = rustux().join("target/x86_64-unknown-uefi/release/kernel.efi");
    if !k.exists() {
        eprintln!("kernel.efi missing, building Rustux kernel...");
        let st = run_cmd(Command::new("make").arg("-j8").current_dir(rustux()));
        if !st.success() {
            die("kernel build failed");
        }
    }
    if !k.exists() {
        die("kernel.efi still missing after build");
    }
    k
}

fn image() {
    build();
    let out = out_dir();
    fs::create_dir_all(&out).unwrap();

    // ---- initrd: /init + /bin/* ----
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut cpio_links: Vec<(String, String)> = Vec::new();
    // pid 1: the compositor for now (there is no init port yet); hello stays a /bin test.
    // `--test-init` boots the serial-console shell-pipeline test instead (no GUI).
    let test_init = std::env::args().any(|a| a == "--test-init") || std::env::var("RUSTUXOS_TEST_INIT").is_ok();
    let init_name = if test_init { "tshtest" } else { "init" };
    let init_prog = fs::read(target_dir().join(init_name)).expect("init binary");
    entries.push(("init".to_string(), init_prog));
    if !test_init {
        // The compositor is now a session program, not pid 1.
        if let Ok(data) = fs::read(target_dir().join("compositor")) {
            entries.push(("bin/compositor".to_string(), data));
        }
    }
    if test_init {
        // The testsuite expects the real filesystem layout: /bin/init must exist
        // even though tshtest is pid 1 in this image.
        if let Ok(data) = fs::read(target_dir().join("init")) {
            entries.push(("bin/init".to_string(), data));
        }
        // The test needs sh and the tools it runs, nothing else.
        for b in ["sh", "seq", "tail", "echo", "tr", "wc", "ls", "head", "gzip", "zcat", "printf", "sort", "grep", "cat"] {
            if let Ok(data) = fs::read(target_dir().join(b)) {
                entries.push((format!("bin/{b}"), data));
            }
        }
    } else if let Ok(data) = fs::read(target_dir().join("tshtest")) {
        entries.push(("bin/tshtest".to_string(), data));
    }
    for b in userland_bins() {
        let data = fs::read(target_dir().join(b)).expect("userland binary");
        entries.push((format!("bin/{b}"), data));
    }
    if let Ok(m) = std::env::var("RUSTUXOS_UTEST_MODULE") {
        entries.push(("etc/utest-module".to_string(), m.into_bytes()));
    }
    // The compositor's fonts, same paths as vibeOS (/fonts/*.ttf).
    for f in ["Lato-Regular.ttf", "Lato-Light.ttf", "SourceCodePro-Regular.ttf"] {
        let data = fs::read(PathBuf::from("vibeOS/assets/fonts").join(f))
            .unwrap_or_else(|e| die(&format!("font {f}: {e}")));
        entries.push((format!("fonts/{f}"), data));
    }
    // Desktop shell data, same paths as vibeOS (/etc/*).
    for f in ["apps.conf", "hosts"] {
        let data = fs::read(PathBuf::from("vibeOS/assets/etc").join(f))
            .unwrap_or_else(|e| die(&format!("etc {f}: {e}")));
        entries.push((format!("etc/{f}"), data));
    }
    // ---- Debian userland payload (from the kernel tree's proven set) ----
    // The same binaries the kernel's own initrds carry: real shells, the
    // busybox multicall binary, dpkg/apt, the ncurses runtime and QEMU's
    // slirp DNS. Everything is a file the kernel is already tested against.
    if !test_init {
        let ku = linux_rust();
        let mut put = |src: &std::path::Path, arc: &str| {
            let data = fs::read(src)
                .unwrap_or_else(|e| die(&format!("{}: {e}", src.display())));
            entries.push((arc.to_string(), data));
        };
        // Shells and the multicall toolbox.
        put(&ku.join("kernel/user/bash"), "bin/bash");
        put(&ku.join("kernel/user/dash"), "bin/dash");
        put(&ku.join("kernel/user/busybox"), "bin/busybox");
        put(&ku.join("kernel/user/htop"), "bin/htop");
        // dpkg + its runtime (real .deb installs).
        for (src, arc) in [
            ("kernel/user/dpkg", "usr/bin/dpkg"),
            ("kernel/user/dpkg-deb", "usr/bin/dpkg-deb"),
            ("kernel/user/dpkg-query", "usr/bin/dpkg-query"),
            ("kernel/user/dpkg-split", "usr/bin/dpkg-split"),
            ("kernel/user/ldconfig", "sbin/ldconfig"),
            ("kernel/user/ldconfig", "usr/sbin/ldconfig"),
        ] {
            put(&ku.join(src), arc);
        }
        for e in fs::read_dir(ku.join("kernel/user/libdpkg")).unwrap() {
            let e = e.unwrap();
            put(
                &e.path(),
                &format!("lib/x86_64-linux-gnu/{}", e.file_name().to_string_lossy()),
            );
        }
        // apt + its helper tree, methods, tables and ~40 runtime libs.
        for (src, arc) in [
            ("apt-get", "usr/bin/apt-get"),
            ("apt-helper", "usr/lib/apt/apt-helper"),
            ("gpgv", "usr/bin/gpgv"),
            // apt-key shim (kernel/user/aptkey.c): translates the gpgv
            // method's `apt-key ... verify --status-fd N SIG DATA` call into
            // a direct gpgv exec — the real apt-key is a shell script and
            // the kernel has no shebang exec.
            ("apt-key", "usr/bin/apt-key"),
        ] {
            put(&ku.join("kernel/user/aptroot").join(src), arc);
        }
        // `apt` itself: the host binary links exactly the libapt-pkg the
        // kernel's aptroot ships (verified byte-identical) — all other deps
        // ride the lib scan below.
        put(Path::new("/usr/bin/apt"), "usr/bin/apt");
        for e in fs::read_dir(ku.join("kernel/user/aptroot/methods")).unwrap() {
            let e = e.unwrap();
            put(
                &e.path(),
                &format!("usr/lib/apt/methods/{}", e.file_name().to_string_lossy()),
            );
        }
        for e in fs::read_dir(ku.join("kernel/user/aptroot/dpkgtables")).unwrap() {
            let e = e.unwrap();
            put(
                &e.path(),
                &format!("usr/share/dpkg/{}", e.file_name().to_string_lossy()),
            );
        }
        for e in fs::read_dir(ku.join("kernel/user/aptroot")).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("lib")
                && name != "libc.so.6"
                && name != "libm.so.6"
                && e.path().is_file()
            {
                put(&e.path(), &format!("lib/x86_64-linux-gnu/{name}"));
            }
        }
        // Runtime: dynamic loader, libc, ncurses stack, terminfo, DNS.
        for (src, arc) in [
            ("kernel/user/libtinfo.so.6", "lib/x86_64-linux-gnu/libtinfo.so.6"),
            ("kernel/user/libncursesw.so.6", "lib/x86_64-linux-gnu/libncursesw.so.6"),
            ("kernel/user/libm.so.6", "lib/x86_64-linux-gnu/libm.so.6"),
            ("kernel/user/terminfo_x/xterm", "usr/share/terminfo/x/xterm"),
            ("kernel/user/resolv.conf", "etc/resolv.conf"),
            ("kernel/user/aptetc/sources.list", "etc/apt/sources.list"),
            ("kernel/user/aptetc/99rustux", "etc/apt/apt.conf.d/99rustux"),
            // Debian archive keyring for signed-by verification (extracted
            // from the debian-archive-keyring deb; bookworm keys inside).
            (
                "kernel/user/aptetc/debian-archive-keyring.gpg",
                "usr/share/keyrings/debian-archive-keyring.gpg",
            ),
            // User/group database + resolver config — whoami, login and NSS
            // all read these.
            ("kernel/user/etc/passwd", "etc/passwd"),
            ("kernel/user/etc/group", "etc/group"),
            // NB: etc/shadow is deliberately NOT packed — it carries a real
            // root sha512crypt hash. Nothing in the guest needs password auth
            // (sshd is pubkey-only); shipping it would expose the hash to
            // offline cracking and arm busybox login/su with it.
            ("kernel/user/etc/hosts", "etc/hosts"),
            ("kernel/user/etc/nsswitch.conf", "etc/nsswitch.conf"),
            ("kernel/user/etc/securetty", "etc/securetty"),
        ] {
            put(&ku.join(src), arc);
        }
        put(
            Path::new("/lib64/ld-linux-x86-64.so.2"),
            "lib64/ld-linux-x86-64.so.2",
        );
        put(
            Path::new("/lib/x86_64-linux-gnu/libc.so.6"),
            "lib/x86_64-linux-gnu/libc.so.6",
        );
        // Mirror override: deb.debian.org is fastly's CDN, which is
        // unreachable from the current host network (post-migration routing —
        // even forced IPv4 fails while the rest of the internet works). Point
        // apt at a national mirror instead; same bookworm content, same
        // signed-by verification. Env override for other hosts.
        let mirror = std::env::var("RUSTUXOS_APT_MIRROR")
            .unwrap_or_else(|_| "ftp.de.debian.org".into());
        for e in entries.iter_mut() {
            if e.0 == "etc/apt/sources.list" {
                let text = String::from_utf8_lossy(&e.1).into_owned();
                e.1 = text
                    .replace("deb.debian.org", &mirror)
                    .into_bytes();
            }
        }
        // busybox multicall applets — symlinks, the set our own userland
        // does not already provide.
        for a in [
            "[", "awk", "basename", "cat", "chgrp", "chmod", "chown", "chroot",
            "clear", "comm", "cp", "cpio", "date", "dd", "df", "dirname", "dmesg",
            "du", "echo", "expr", "free", "ftpget", "ftpput", "groups", "hexdump",
            "hostname", "id", "install", "ip", "ipaddr", "kill", "killall",
            "less", "ln", "logname", "ls", "md5sum", "mkdir", "mkfifo", "mktemp",
            "more", "mount", "mountpoint", "mv", "netstat", "nice", "nl", "nohup",
            "nproc", "nslookup", "od", "pgrep", "pidof", "pkill", "printenv",
            "printf", "ps", "pstree", "pwd", "readlink", "realpath", "reboot",
            "reset", "rev", "rm", "rmdir", "route", "seq", "setsid", "sha1sum",
            "sha256sum", "sha512sum", "sleep", "stat", "strings", "stty", "sync",
            "tac", "tee", "telnet", "test", "time", "timeout", "top", "touch",
            "traceroute", "tree", "truncate", "tty", "umount", "uname", "unlink",
            "uptime", "users", "usleep", "vi", "watch", "which", "who", "whoami",
            "xargs", "xxd", "yes",
        ] {
            cpio_links.push((format!("bin/{a}"), "/bin/busybox".to_string()));
        }
        cpio_links.push(("sbin/start-stop-daemon".to_string(), "/bin/busybox".to_string()));
        cpio_links.push(("usr/sbin/start-stop-daemon".to_string(), "/bin/busybox".to_string()));
    }
    // The kernel's nvdriver firmware selftests need these blobs in the
    // initrd regardless of what userland we boot.
    for (src, arc) in [
        ("kernel/user/gsp-test.bin", "nvidia/ga102/gsp-test.bin"),
        ("kernel/user/gsp-big.bin", "nvidia/ga102/gsp-big.bin"),
    ] {
        let data = fs::read(linux_rust().join(src))
            .unwrap_or_else(|e| die(&format!("{src}: {e}")));
        entries.push((arc.to_string(), data));
    }
    let initrd = out.join("initrd.cpio");
    write_cpio(&initrd, &entries, &cpio_links);

    // ---- crc32 the kernel's loader verifies ----
    let crc = crc32(&fs::read(&initrd).unwrap());
    fs::write(out.join("initrd.crc"), format!("{crc:08x}\n")).unwrap();

    // ---- ESP image: superfloppy FAT, the layout `make run` boots in Rustux ----
    let esp = out.join("esp.img");
    let st = run_cmd(Command::new("dd")
        .arg("if=/dev/zero")
        .arg(format!("of={}", esp.display()))
        .args(["bs=1M", "count=192"]));
    if !st.success() {
        die("dd failed");
    }
    let mkfs_out = Command::new("mformat")
        .arg("-i")
        .arg(&esp)
        .arg("::")
        .output()
        .expect("mformat spawn");
    if !mkfs_out.status.success() {
        die(&format!("mformat failed: {}", String::from_utf8_lossy(&mkfs_out.stderr)));
    }
    for dir in ["::/EFI", "::/EFI/BOOT"] {
        let st = run_cmd(Command::new("mmd").arg("-i").arg(&esp).arg(dir));
        if !st.success() {
            die("mmd failed (ESP dirs)");
        }
    }
    let copies = [
        (kernel_efi(), "::/EFI/BOOT/BOOTX64.EFI"),
        (initrd.clone(), "::/initrd.cpio"),
        (out.join("initrd.crc"), "::/initrd.crc"),
    ];
    for (src, dst) in copies {
        let st = run_cmd(Command::new("mcopy")
            .arg("-i")
            .arg(&esp)
            .arg(&src)
            .arg(dst));
        if !st.success() {
            die("mcopy failed");
        }
    }
    eprintln!("image: {}", esp.display());
}

/// Bootable hybrid ISO — same xorriso/El Torito recipe as the kernel
/// repo's rustux-demo.iso: BIOS stub entry + ESP superfloppy as the
/// UEFI boot image, isohybrid MBR for dd-to-USB. Run `image` first.
fn iso() {
    let out = out_dir();
    let esp = out.join("esp.img");
    let initrd = out.join("initrd.cpio");
    for f in [&esp, &initrd] {
        if !f.exists() {
            die(&format!("{} missing — run `cargo xtask image` first", f.display()));
        }
    }
    let isoroot = out.join("isoroot");
    let _ = fs::remove_dir_all(&isoroot);
    fs::create_dir_all(isoroot.join("EFI/BOOT")).unwrap();
    fs::copy(kernel_efi(), isoroot.join("EFI/BOOT/BOOTX64.EFI")).unwrap();
    fs::copy(&initrd, isoroot.join("initrd.cpio")).unwrap();
    fs::copy(&esp, isoroot.join("esp.img")).unwrap();
    // 512B BIOS stub: signature-only (the stub never runs — we only
    // support UEFI) so the El Torito catalog matches distro media.
    let mut stub = vec![0xFAu8, 0xFC, 0xF4];
    stub.resize(510, 0xF4);
    stub.extend_from_slice(&[0x55, 0xAA]);
    fs::write(isoroot.join("biosboot.img"), &stub).unwrap();

    let iso = out.join("rustuxos-desktop.iso");
    let st = run_cmd(Command::new("xorriso")
        .args([
            "-as", "mkisofs",
            "-o",
        ])
        .arg(&iso)
        .args([
            "-V", "RUSTUXOS",
            "-J", "-r",
            "-b", "biosboot.img",
            "-no-emul-boot", "-boot-load-size", "4", "-boot-info-table",
            "-eltorito-alt-boot",
            "-e", "esp.img", "-no-emul-boot",
            "-isohybrid-mbr", "/usr/lib/syslinux/mbr/gptmbr.bin",
            "-isohybrid-gpt-basdat",
        ])
        .arg(&isoroot));
    if !st.success() {
        die("xorriso failed");
    }
    eprintln!("iso: {}", iso.display());
}

/// crc32 (IEEE) — the kernel checks the initrd against this.
fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = !0;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb88320 } else { crc >> 1 };
        }
    }
    !crc
}

// QEMU hardware profile mirrors the Rustux Makefile `run` target: the
// kernel's boot selftests probe for real devices (NVMe for the MSI-X
// decode proof, e1000e, virtio-net, ...). Disk images are the kernel
// repo's own test artifacts, attached read-only/copy-on-write via
// -snapshot.
fn linux_rust() -> PathBuf {
    PathBuf::from(env::var("LINUX_RUST").unwrap_or_else(|_| "/home/zorin/linux-rust".into()))
}

fn qemu_base(c: &mut Command) {
    let esp = out_dir().join("esp.img");
    let ovmf = env::var("OVMF").unwrap_or_else(|_| "/usr/share/ovmf/OVMF.fd".into());
    let lr = linux_rust();
    let virtio = lr.join("kernel/src/virtio_test.img");
    let gpt = lr.join("kernel/src/gpt_test.img");
    let cdrom = lr.join("kernel/src/cdtest.iso");
    let rom = lr.join("roms/test-rom.bin");
    c.args([
        "-machine", "q35",
        "-m", "1G",
        "-smp", "1",
        "-cpu", "qemu64,+rdrand,+smep,+umip",
        "-bios", &ovmf,
        "-drive",
    ]);
    c.arg(format!("file={},format=raw,if=ide", esp.display()));
    c.arg("-drive");
    c.arg(format!("file={},format=raw,media=cdrom,if=ide,index=2", cdrom.display()));
    c.arg("-drive");
    c.arg(format!("file={},format=raw,if=virtio", virtio.display()));
    c.arg("-drive");
    c.arg(format!("file={},format=raw,if=none,id=nvm0", virtio.display()));
    c.arg("-drive");
    c.arg(format!("file={},format=raw,if=none,id=nvm1", virtio.display()));
    c.arg("-drive");
    c.arg(format!("file={},format=raw,if=none,id=nvm2", gpt.display()));
    c.args([
        "-device", "nvme,id=nvme0,serial=nv0",
        "-device", "nvme-ns,drive=nvm0,nsid=1",
        "-device", "nvme-ns,drive=nvm1,nsid=2",
        "-device", "nvme-ns,drive=nvm2,nsid=3",
        "-netdev", "user,id=n0",
    ]);
    c.arg("-device");
    c.arg(format!("e1000e,netdev=n0,romfile={}", rom.display()));
    c.args([
        "-netdev", "user,id=n1",
        "-device", "virtio-net-pci-non-transitional,netdev=n1",
        "-device", "virtio-rng-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-tablet-pci",
        "-snapshot",
        "-serial", &env::var("RUSTUXOS_SERIAL").unwrap_or_else(|_| "stdio".into()),
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
        "-no-reboot",
    ]);
}

fn qemu(args: &[&str]) -> ExitStatus {
    let mut c = Command::new("qemu-system-x86_64");
    qemu_base(&mut c);
    c.args(args);
    run_cmd(&mut c)
}

fn run() {
    image();
    qemu(&["-display", "gtk"]);
}

/// Boots the test-init image (serial shell pipeline tests + /bin/tests), headless,
/// serial captured to /tmp/qemu-tests.log for the utest iteration loop.
fn run_tests() {
    // image() reads the flag from args; here it is implicit.
    // SAFETY: single-threaded host tool, set before any thread spawns.
    unsafe { std::env::set_var("RUSTUXOS_TEST_INIT", "1") };
    image();
    qemu(&["-display", "none"]);
}

fn test_boot() {
    image();
    eprintln!("test: booting, expecting the init startup line within 75s...");
    let mut c = Command::new("timeout");
    c.arg("75").arg("qemu-system-x86_64");
    qemu_base(&mut c);
    c.args(["-display", "none"]);
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = c.output().expect("qemu spawn");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if text.contains("compositor:") && text.contains("apps,") {
        eprintln!("boot test: PASS (desktop session up)");
    } else if text.contains("init: pid") {
        eprintln!("boot test: PASS (init up; no session marker — see the kernel WIP panic note)");
    } else {
        eprintln!("boot test: FAIL — marker missing. output tail:\n{}", &text[text.len().saturating_sub(4000)..]);
        std::process::exit(1);
    }
}

fn main() {
    let mut it = env::args().skip(1);
    match it.next().as_deref() {
        Some("build") => build(),
        Some("image") => image(),
        Some("iso") => iso(),
        Some("run") => run(),
        Some("run-tests") => run_tests(),
        Some("test") => test_boot(),
        _ => {
            eprintln!("usage: cargo xtask [build|image|run|test]");
            std::process::exit(2);
        }
    }
}

// silence unused warning for the helper used in older flows
#[allow(dead_code)]
fn _unused(_: &mut dyn Write) {}
