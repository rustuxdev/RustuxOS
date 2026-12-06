//! tshtest: serial-console test init — runs shell pipelines through the session
//! machinery and prints the results on the serial console. Packed as /init by
//! `cargo xtask image --test-init` to verify sh/spawn/pipelines without the GUI
//! (the compositor's long runs currently hit a parallel-kernel WIP panic).

#![no_std]
#![no_main]

extern crate alloc;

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

fn main() -> i32 {
    println!("tshtest: alive");
    let input = console_handle(0);
    let output = console_handle(1);
    let mut fails = 0;
    let cases: [&str; 6] = [
        "seq 1 5 | tail -2",
        "echo Hello World | tr a-z A-Z | wc -c",
        "ls /bin | head -3",
        "gzip -c /etc/hosts | zcat | wc -c",
        "printf 'b\\nc\\na\\n' | sort | head -1",
        "grep -c bin /etc/apps.conf",
    ];
    for c in cases {
        let code = run(c, &input, &output);
        println!("tshtest: [{}] -> {}", c, code);
        if code != 0 {
            fails += 1;
        }
    }
    println!("tshtest: done fails={}", fails);
    if fails > 0 { 1 } else { 0 }
}
