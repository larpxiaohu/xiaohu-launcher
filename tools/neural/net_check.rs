//! Runs a file of weights through the game's own code (`brain/net.rs`), outside
//! the game. `netfile.py` compiles it with plain `rustc` and calls it:
//!
//!   net_check <weights> <inputs, f32> <outputs, f32>
//!
//! Every row of inputs is one frame, in order, from a fresh start. It prints the
//! time a frame (all in the caches, and after other work has emptied them, as in
//! the game) and fails if a step allocates.
//!
//! Licensed under GPL-3.0-or-later.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

#[path = "../../crates/xiaohu-gpu/src/brain/net.rs"]
mod net;

struct Counting;
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: passes everything on to `System`.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, weights, inputs, outputs] = &args[..] else {
        eprintln!("net_check <weights> <inputs> <outputs>");
        std::process::exit(2);
    };
    let file = std::fs::read(weights).expect("the weights");
    let mut net = match net::Net::load(&file) {
        Ok(net) => net,
        Err(why) => {
            eprintln!("no network: {why}");
            std::process::exit(1);
        }
    };
    let frames: Vec<f32> = std::fs::read(inputs)
        .expect("the inputs")
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| f32::from_le_bytes(b))
        .collect();
    let (wide, count) = (net.inputs(), frames.len() / net.inputs());
    let mut y = vec![0.0f32; net.outputs()];
    let mut all = Vec::with_capacity(count * y.len() * 4);

    let before = ALLOCATIONS.load(Relaxed);
    for frame in frames.chunks_exact(wide) {
        assert!(net.step(frame, &mut y));
        for v in &y {
            all.extend(v.to_le_bytes());
        }
    }
    let allocations = ALLOCATIONS.load(Relaxed) - before;
    std::fs::write(outputs, &all).expect("the outputs");
    // Once more from the start: the same, or `reset` has left something behind.
    net.reset();
    for (frame, want) in frames.chunks_exact(wide).zip(all.chunks_exact(y.len() * 4)) {
        net.step(frame, &mut y);
        assert!(
            y.iter()
                .flat_map(|v| v.to_le_bytes())
                .eq(want.iter().copied()),
            "reset"
        );
    }

    // In the caches: runs of 100 frames, the middle one of 200 runs.
    let mut frame = frames.chunks_exact(wide).cycle();
    let mut warm = Vec::new();
    for _ in 0..200 {
        let start = Instant::now();
        for _ in 0..100 {
            net.step(black_box(frame.next().unwrap()), &mut y);
            black_box(&y);
        }
        warm.push(start.elapsed().as_secs_f64() * 1e6 / 100.0);
    }
    // One frame at a time, 64 MB of other memory read before each.
    let other = vec![1u8; 64 << 20];
    let mut cold = Vec::new();
    for _ in 0..200 {
        black_box(
            other
                .iter()
                .step_by(64)
                .map(|&b| usize::from(b))
                .sum::<usize>(),
        );
        let start = Instant::now();
        net.step(black_box(frame.next().unwrap()), &mut y);
        black_box(&y);
        cold.push(start.elapsed().as_secs_f64() * 1e6);
    }
    warm.sort_by(f64::total_cmp);
    cold.sort_by(f64::total_cmp);
    println!(
        "frames {count} allocations {allocations} warm_us {:.2} cold_us {:.2} cold_p95_us {:.2}",
        warm[100], cold[100], cold[190]
    );
    if allocations != 0 {
        std::process::exit(1);
    }
}
