//! Sonic speed change: lengths, pitch kept, pass-through at 1.0, and a 10-minute budget.

mod common;

use std::f64::consts::TAU;
use std::time::{Duration, Instant};

use common::{budget_lock, frequency};
use prestissimo_bookplayer::sonic::change_speed;
use prestissimo_bookplayer::Sonic;

const RATE: u32 = 44_100;

fn sine_220(seconds: f64, channels: usize) -> Vec<f32> {
    let frames = (seconds * RATE as f64) as usize;
    let mut out = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let v = ((i as f64 * TAU * 220.0 / RATE as f64).sin() * 0.5) as f32;
        out.extend(std::iter::repeat_n(v, channels));
    }
    out
}

fn check_speed(speed: f64, channels: usize) {
    let input = sine_220(5.0, channels);
    let out = change_speed(&input, RATE, channels, speed);
    let want = (input.len() / channels) as f64 / speed;
    let got = (out.len() / channels) as f64;
    let length_error = (got - want).abs() / want;
    let freq = frequency(&out, RATE, channels);
    println!("{speed}x, {channels} ch: {got} frames (want {want:.0}, off {:.3}%), {freq:.2} Hz", length_error * 100.0);
    assert!(length_error < 0.02, "{speed}x: {got} frames, want {want:.0}");
    assert!((freq - 220.0).abs() / 220.0 < 0.02, "{speed}x: {freq:.2} Hz, want 220");
}

#[test]
fn sine_at_one_and_a_half_keeps_its_pitch() {
    check_speed(1.5, 1);
}

#[test]
fn sine_at_double_keeps_its_pitch() {
    check_speed(2.0, 1);
}

#[test]
fn stereo_and_the_ends_of_the_range() {
    check_speed(2.0, 2);
    check_speed(3.0, 1);
    check_speed(0.5, 1);
    check_speed(0.75, 2);
}

#[test]
fn speed_one_passes_audio_through_unchanged() {
    let input = sine_220(3.0, 2);
    let out = change_speed(&input, RATE, 2, 1.0);
    assert_eq!(out.len(), input.len());
    assert_eq!(out, input);
}

#[test]
fn streaming_in_small_pieces_matches_the_whole() {
    let input = sine_220(4.0, 1);
    let mut sonic = Sonic::new(RATE, 1);
    sonic.set_speed(1.8);
    let mut out = Vec::new();
    for piece in input.chunks(441) {
        sonic.write(piece);
        sonic.read_all(&mut out);
    }
    sonic.flush();
    sonic.read_all(&mut out);
    let whole = change_speed(&input, RATE, 1, 1.8);
    let diff = (out.len() as i64 - whole.len() as i64).abs();
    assert!(diff < 50, "{} vs {}", out.len(), whole.len());
    assert!((frequency(&out, RATE, 1) - 220.0).abs() < 4.4);
}

#[test]
fn speed_changes_mid_stream_add_up() {
    // 2 s at 1x, then 2 s at 2x: about 3 s out.
    let input = sine_220(4.0, 1);
    let half = input.len() / 2;
    let mut sonic = Sonic::new(RATE, 1);
    let mut out = Vec::new();
    sonic.write(&input[..half]);
    sonic.read_all(&mut out);
    sonic.set_speed(2.0);
    sonic.write(&input[half..]);
    sonic.flush();
    sonic.read_all(&mut out);
    let secs = out.len() as f64 / RATE as f64;
    assert!((secs - 3.0).abs() < 0.06, "{secs}");
}

/// Ten minutes of 48 kHz stereo voice-like audio, the largest a render thread sees between two
/// track changes in a long chapter, at 3x and 1.5x. The player needs at least 20x real time for
/// decoding plus speed change together; Sonic alone must stay well inside that.
#[test]
fn ten_minutes_of_stereo_within_budget() {
    let _lock = budget_lock();
    let rate = 48_000u32;
    let frames = 600 * rate as usize;
    let mut voice = common::voice(rate);
    let input: Vec<f32> = (0..frames)
        .flat_map(|f| {
            let v = voice(f, 0) as f32 / 32768.0;
            [v, v]
        })
        .collect();
    for (speed, budget) in [(3.0, Duration::from_secs(3)), (1.5, Duration::from_secs(3))] {
        let start = Instant::now();
        let out = change_speed(&input, rate, 2, speed);
        let took = start.elapsed();
        let want = frames as f64 / speed;
        let got = (out.len() / 2) as f64;
        println!(
            "budget: 10 min of 48 kHz stereo at {speed}x in {:.2} s ({:.0}x real time), {got} frames",
            took.as_secs_f64(),
            600.0 / took.as_secs_f64()
        );
        assert!((got - want).abs() / want < 0.02, "{got} vs {want}");
        assert!(took < budget, "{speed}x took {took:?}, budget {budget:?}");
    }
}
