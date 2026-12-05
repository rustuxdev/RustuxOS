#![no_std]
#![no_main]

extern crate alloc;

vibe_rt::entry!(main);

fn main() {
    vibe_rt::println!("hello from RustuxOS userland!");
    vibe_rt::println!(
        "pid {} argc {}",
        vibe_rt::process::pid(),
        vibe_rt::process::args().count()
    );
    let now = vibe_rt::time::Instant::now();
    let s = alloc::string::String::from("alloc works");
    vibe_rt::println!("{} at {} ns", s, now.as_nanos());
    for a in vibe_rt::process::args() {
        vibe_rt::println!("arg: {}", a);
    }
}
