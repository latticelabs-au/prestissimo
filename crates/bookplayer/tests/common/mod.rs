//! Test helpers: generated WAV files and a scratch folder.
#![allow(dead_code)]

use std::f64::consts::TAU;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Heavy or timing-sensitive tests take this so they never share the CPU with each other.
pub fn budget_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A fresh folder under the system temp folder, removed when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Scratch {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("prestissimo-bookplayer-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp folder");
        Scratch(dir)
    }

    pub fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes a 16-bit PCM WAV file: a 44-byte header, then `frames` frames from `sample(frame, channel)`.
pub fn write_wav(
    path: &Path,
    rate: u32,
    channels: u16,
    frames: usize,
    mut sample: impl FnMut(usize, usize) -> i16,
) -> io::Result<()> {
    let data_len = (frames * channels as usize * 2) as u32;
    let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_len).to_le_bytes())?;
    w.write_all(b"WAVE")?;
    w.write_all(b"fmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?; // PCM
    w.write_all(&channels.to_le_bytes())?;
    w.write_all(&rate.to_le_bytes())?;
    w.write_all(&(rate * channels as u32 * 2).to_le_bytes())?;
    w.write_all(&(channels * 2).to_le_bytes())?;
    w.write_all(&16u16.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_len.to_le_bytes())?;
    let mut buf = Vec::with_capacity(channels as usize * 2);
    for f in 0..frames {
        buf.clear();
        for c in 0..channels as usize {
            buf.extend_from_slice(&sample(f, c).to_le_bytes());
        }
        w.write_all(&buf)?;
    }
    w.flush()
}

/// A sine at `freq` Hz and `amplitude` (0 to 1) as 16-bit samples.
pub fn sine(freq: f64, rate: u32, amplitude: f64) -> impl FnMut(usize, usize) -> i16 {
    move |f, _| ((f as f64 * TAU * freq / rate as f64).sin() * amplitude * 32767.0).round() as i16
}

/// A voice-like signal: a fundamental gliding between 100 and 250 Hz with two harmonics and a
/// syllable-rate loudness swell, so pitch detection has real work to do.
pub fn voice(rate: u32) -> impl FnMut(usize, usize) -> i16 {
    let mut phase = 0.0f64;
    let mut last = usize::MAX;
    let mut value = 0i16;
    move |f, _| {
        if f != last {
            last = f;
            let t = f as f64 / rate as f64;
            let pitch = 175.0 + 75.0 * (t * TAU * 0.3).sin();
            phase += TAU * pitch / rate as f64;
            let swell = 0.55 + 0.45 * (t * TAU * 4.0).sin();
            let s = phase.sin() + 0.5 * (2.0 * phase).sin() + 0.25 * (3.0 * phase).sin();
            value = (s / 1.75 * swell * 0.6 * 32767.0) as i16;
        }
        value
    }
}

/// Upward zero crossings per second of the first channel.
pub fn frequency(samples: &[f32], rate: u32, channels: usize) -> f64 {
    let mono: Vec<f32> = samples.iter().step_by(channels).copied().collect();
    let crossings = mono.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    crossings as f64 / (mono.len() as f64 / rate as f64)
}

/// The longest run of near-silent frames (first channel), in frames.
pub fn longest_quiet_run(samples: &[f32], channels: usize, threshold: f32) -> usize {
    let mut best = 0;
    let mut run = 0;
    for s in samples.iter().step_by(channels) {
        if s.abs() < threshold {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}
