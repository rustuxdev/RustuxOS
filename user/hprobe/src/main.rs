//! hprobe: startup-handle probe — prints what the spawn machinery delivered.
#![no_std]
#![no_main]

use vibe_rt::handle::AsHandle;
use vibe_rt::{println, process};

vibe_rt::entry!(main);

fn main() -> i32 {
    println!("hprobe: alive");
    for i in 0..6usize {
        match process::take_startup_handle(i) {
            Some(h) => {
                let info = h.info();
                match info {
                    Ok(inf) => println!("hprobe: slot {} -> type {}", i, inf.obj_type),
                    Err(e) => println!("hprobe: slot {} -> info err {:?}", i, e),
                }
                let _ = h.into_raw();
            }
            None => println!("hprobe: slot {} -> none", i),
        }
    }
    println!("hprobe: done");
    0
}
