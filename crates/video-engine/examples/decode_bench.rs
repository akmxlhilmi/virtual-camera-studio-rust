//! Decode throughput: `cargo run --release -p video-engine --example decode_bench <file> [frames]`.
//! Prints ms per frame for decode (+ RGB conversion) and for compose at 1080p.
use std::time::Instant;
use video_engine::{Transform, compose::compose, decoder};

fn main() {
    let path = std::env::args().nth(1).expect("usage: decode_bench <file> [frames]");
    let n: usize = std::env::args().nth(2).and_then(|a| a.parse().ok()).unwrap_or(120);
    decoder::init_thread().unwrap();
    let mut d = decoder::Decoder::open(path.as_ref()).unwrap();
    println!("{}x{} {:?}", d.width, d.height, d.duration);
    let t = Instant::now();
    let mut frames = vec![];
    while frames.len() < n {
        match d.read_frame().unwrap() {
            Some(f) => frames.push(f),
            None => break,
        }
    }
    println!("decode: {:.2} ms/frame over {}", t.elapsed().as_secs_f64() * 1000.0 / frames.len() as f64, frames.len());
    let mut out = vec![0u8; 1920 * 1080 * 4];
    let t = Instant::now();
    for f in &frames {
        compose(f, &Transform::default(), &mut out, 1920, 1080);
    }
    println!("compose 1080p: {:.2} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / frames.len() as f64);
    let mut nv12 = vec![0u8; 1920 * 1080 * 3 / 2];
    let t = Instant::now();
    for _ in 0..30 {
        shared_memory::rgba_to_nv12(&out, 1920, 1080, &mut nv12);
    }
    println!("nv12 1080p: {:.2} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / 30.0);
}
