//! The Media Foundation decoder on generated WAV files: format, duration, sample values, seek
//! accuracy, errors, and a 10-minute budget.

mod common;

use std::time::{Duration, Instant};

use common::{budget_lock, sine, write_wav, Scratch};
use prestissimo_bookplayer::{Decoder, ErrorKind, Format};

const RATE: u32 = 44_100;

/// Left a 440 Hz sine, right a 660 Hz one, as the 16-bit values written.
fn expected(frame: usize, channel: usize) -> i16 {
    let freq = if channel == 0 { 440.0 } else { 660.0 };
    sine(freq, RATE, 0.5)(frame, channel)
}

fn decode_all(d: &mut Decoder) -> (f64, Vec<f32>) {
    let mut first = None;
    let mut all = Vec::new();
    while let Some(b) = d.read().expect("read") {
        first.get_or_insert(b.time);
        all.extend_from_slice(&b.samples);
    }
    (first.unwrap_or(f64::NAN), all)
}

#[test]
fn decodes_a_wav_with_its_format_length_and_values() {
    let dir = Scratch::new("decode");
    let path = dir.path("tones.wav");
    let frames = 3 * RATE as usize;
    write_wav(&path, RATE, 2, frames, expected).unwrap();

    let mut d = Decoder::open(path.to_str().unwrap()).expect("open");
    assert_eq!(d.format(), Format { sample_rate: RATE, channels: 2 });
    let duration = d.duration().expect("duration");
    assert!((duration - 3.0).abs() < 0.001, "duration {duration}");

    let (first, all) = decode_all(&mut d);
    assert_eq!(first, 0.0);
    assert_eq!(all.len(), frames * 2, "every frame, once");
    let mut worst = 0.0f32;
    for (i, &s) in all.iter().enumerate() {
        let want = expected(i / 2, i % 2) as f32 / 32768.0;
        worst = worst.max((s - want).abs());
    }
    assert!(worst < 1e-4, "largest sample error {worst}");
}

#[test]
fn decodes_mono_at_its_own_rate() {
    let dir = Scratch::new("decode-mono");
    let path = dir.path("mono.wav");
    write_wav(&path, 22_050, 1, 22_050, sine(300.0, 22_050, 0.4)).unwrap();
    let mut d = Decoder::open(path.to_str().unwrap()).expect("open");
    assert_eq!(d.format(), Format { sample_rate: 22_050, channels: 1 });
    let (_, all) = decode_all(&mut d);
    assert_eq!(all.len(), 22_050);
}

#[test]
fn seeks_land_where_asked() {
    let dir = Scratch::new("seek");
    let path = dir.path("tones.wav");
    write_wav(&path, RATE, 2, 3 * RATE as usize, expected).unwrap();
    let mut d = Decoder::open(path.to_str().unwrap()).expect("open");

    for target in [1.25, 0.5, 2.0, 0.0, 2.9] {
        d.seek(target).expect("seek");
        let b = d.read().expect("read").expect("a block after the seek");
        assert!((b.time - target).abs() < 0.050, "asked {target}, landed {}", b.time);
        // The first sample is the one at the reported time.
        let frame = (b.time * RATE as f64).round() as usize;
        for c in 0..2 {
            let want = expected(frame, c) as f32 / 32768.0;
            assert!((b.samples[c] - want).abs() < 1e-3, "at {target} ch {c}: {} vs {want}", b.samples[c]);
        }
        println!("seek {target}: landed {:.4}", b.time);
    }

    // Past the end: nothing more to read.
    d.seek(3.5).expect("seek past the end");
    assert!(d.read().expect("read").is_none());
    // And back again.
    d.seek(1.0).expect("seek back");
    assert!(d.read().expect("read").is_some());
}

#[test]
fn missing_and_undecodable_files_say_so() {
    let dir = Scratch::new("errors");
    let missing = dir.path("nothing here.wav");
    let e = Decoder::open(missing.to_str().unwrap()).expect_err("missing file");
    println!("missing: {:?} {:#x}", e.kind(), e.code().unwrap_or(0));
    assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
    assert_eq!(e.message(), "The file was not found.");

    let junk = dir.path("junk.mp3");
    std::fs::write(&junk, vec![0x5Au8; 64 * 1024]).unwrap();
    let e = Decoder::open(junk.to_str().unwrap()).expect_err("junk file");
    println!("junk: {:?} {:#x}", e.kind(), e.code().unwrap_or(0));
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(e.message(), "Windows cannot decode this file.");
}

/// A 10-minute 48 kHz stereo file (115 MB as WAV: as large as a single audiobook part gets in
/// samples) decoded end to end.
#[test]
fn ten_minutes_decode_within_budget() {
    let _lock = budget_lock();
    let dir = Scratch::new("decode-budget");
    let path = dir.path("long.wav");
    let rate = 48_000;
    let frames = 600 * rate as usize;
    write_wav(&path, rate, 2, frames, common::voice(rate)).unwrap();

    let start = Instant::now();
    let mut d = Decoder::open(path.to_str().unwrap()).expect("open");
    let mut total = 0usize;
    while let Some(b) = d.read().expect("read") {
        total += b.frames();
    }
    let took = start.elapsed();
    println!("budget: decoded 10 min of 48 kHz stereo in {:.2} s ({:.0}x real time)", took.as_secs_f64(), 600.0 / took.as_secs_f64());
    assert_eq!(total, frames);
    assert!(took < Duration::from_secs(3), "decoding took {took:?}");
}
