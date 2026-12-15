//! Probes a source the way the player opens it: its format and length, the first second of
//! audio, and a seek to the middle. Prints timings and the format, never the source (a URL may
//! carry a token).
//!
//! ```text
//! .\build.ps1 run --release -p prestissimo-bookplayer --example probe -- <path or URL>
//! ```

use prestissimo_bookplayer::Decoder;
use std::time::Instant;

fn main() {
    let source = std::env::args().nth(1).expect("give a path or URL");
    let t = Instant::now();
    let mut decoder = match Decoder::open(&source) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("open failed: {e}");
            std::process::exit(1);
        }
    };
    let f = decoder.format();
    let length = decoder.duration().unwrap_or(0.0);
    println!("opened in {:?}: {} Hz, {} channels, {:.1} s", t.elapsed(), f.sample_rate, f.channels, length);
    let read_second = |decoder: &mut Decoder| -> (f64, f64, f32) {
        let (mut heard, mut start, mut peak) = (0.0, None, 0.0f32);
        while heard < 1.0 {
            match decoder.read() {
                Ok(Some(block)) => {
                    start.get_or_insert(block.time);
                    heard += block.duration();
                    peak = block.samples.iter().fold(peak, |p, s| p.max(s.abs()));
                }
                Ok(None) => break,
                Err(e) => {
                    eprintln!("read failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        (start.unwrap_or(0.0), heard, peak)
    };
    let t = Instant::now();
    let (at, heard, peak) = read_second(&mut decoder);
    println!("first second: from {at:.3} s, {heard:.2} s decoded in {:?}, peak {peak:.3}", t.elapsed());
    let middle = length / 2.0;
    let t = Instant::now();
    if let Err(e) = decoder.seek(middle) {
        eprintln!("seek failed: {e}");
        std::process::exit(1);
    }
    let (at, heard, peak) = read_second(&mut decoder);
    println!("seek to {middle:.1} s: landed {at:.3} s, {heard:.2} s decoded, {:?} including the seek, peak {peak:.3}", t.elapsed());
}
