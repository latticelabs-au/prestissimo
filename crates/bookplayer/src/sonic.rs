// Ported from Sonic (https://github.com/waywardgeek/sonic), sonic.c.
// Copyright 2010 Bill Cox. Licensed under the Apache License, Version 2.0; see NOTICE.md.
// Changes from the original: Rust instead of C, 32-bit float samples throughout instead of 16-bit
// integers, speed change only (no pitch, rate or volume stages), and a flush that keeps its play
// time accounting consistent instead of dividing by zero on an empty stream.

//! Speech speed change with the pitch kept: Bill Cox's Sonic algorithm (the one ExoPlayer's
//! `SonicAudioProcessor` uses).
//!
//! Sonic finds the pitch period of the input with the average magnitude difference function
//! (AMDF) on a down-sampled copy, then drops (speeding up) or repeats (slowing down) whole pitch
//! periods, cross-fading across each cut. Between cuts at speeds under 2x it copies input
//! through unchanged (PICOLA), so most of the output is the original audio. Speech stays clear up
//! to about 3x and the pitch never moves.
//!
//! [`Sonic`] is a stream: write interleaved frames in, read frames out as they become available.
//! It keeps up to about 30 ms of input to look for pitch periods; [`Sonic::flush`] drains it at the
//! end. [`change_speed`] does a whole buffer at once.

/// The lowest voice pitch Sonic looks for, in Hz.
const MIN_PITCH: u32 = 65;
/// The highest voice pitch Sonic looks for, in Hz.
const MAX_PITCH: u32 = 400;
/// Pitch detection runs on input down-sampled to about this rate, then refines at full rate.
const AMDF_FREQ: u32 = 4000;

/// The slowest and fastest speeds [`Sonic::set_speed`] accepts (Sonic's own limits).
pub const SONIC_MIN_SPEED: f64 = 0.05;
pub const SONIC_MAX_SPEED: f64 = 20.0;

/// An average sample difference below this counts as no difference (one step of 16-bit audio,
/// which is what the original's integer arithmetic rounds to zero).
const ZERO_DIFF: f32 = 1.0 / 32767.0;

/// A Sonic stream for one sample rate and channel count. Samples are interleaved 32-bit floats.
#[derive(Clone)]
pub struct Sonic {
    rate: u32,
    channels: usize,
    speed: f64,
    /// Input frames not yet turned into output, interleaved.
    input: Vec<f32>,
    /// Output frames ready to read, interleaved.
    output: Vec<f32>,
    /// One mono value per (down-sampled) frame, for pitch detection.
    down: Vec<f32>,
    min_period: usize,
    max_period: usize,
    /// Pitch detection and the cuts look this many frames ahead of the current position.
    max_required: usize,
    skip: usize,
    prev_period: usize,
    prev_min_diff: f32,
    sample_period: f64,
    /// How long the input now buffered should take to play at the speeds it was written at.
    input_play_time: f64,
    /// How far the output's play time is from where it should be: the cuts move it by up to a
    /// pitch period, and unchanged copying brings it back to zero.
    time_error: f64,
}

impl Sonic {
    /// A stream at speed 1.0. `sample_rate` is in Hz; `channels` is at least 1.
    pub fn new(sample_rate: u32, channels: usize) -> Sonic {
        let rate = sample_rate.max(1000);
        let channels = channels.max(1);
        let min_period = (rate / MAX_PITCH) as usize;
        let max_period = (rate / MIN_PITCH) as usize;
        let max_required = 2 * max_period;
        let skip = if rate > AMDF_FREQ { (rate / AMDF_FREQ) as usize } else { 1 };
        Sonic {
            rate,
            channels,
            speed: 1.0,
            input: Vec::with_capacity((max_required + max_required / 4) * channels),
            output: Vec::with_capacity((max_required + max_required / 4) * channels),
            down: vec![0.0; max_required],
            min_period,
            max_period,
            max_required,
            skip,
            prev_period: 0,
            prev_min_diff: 0.0,
            sample_period: 1.0 / rate as f64,
            input_play_time: 0.0,
            time_error: 0.0,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Sets the speed for input written from now on (clamped to Sonic's 0.05 to 20). Input
    /// already written keeps the speed it was written at. Not a number is ignored.
    pub fn set_speed(&mut self, speed: f64) {
        if speed.is_finite() {
            self.speed = speed.clamp(SONIC_MIN_SPEED, SONIC_MAX_SPEED);
        }
    }

    /// Frames written but not yet turned into output.
    pub fn pending_input(&self) -> usize {
        self.input.len() / self.channels
    }

    /// Frames ready to read.
    pub fn available(&self) -> usize {
        self.output.len() / self.channels
    }

    /// Writes interleaved frames and processes what it can. A trailing partial frame is ignored.
    pub fn write(&mut self, samples: &[f32]) {
        let frames = samples.len() / self.channels;
        if frames == 0 {
            return;
        }
        self.input.extend_from_slice(&samples[..frames * self.channels]);
        self.input_play_time += frames as f64 * self.sample_period / self.speed;
        self.process();
    }

    /// Reads up to `out.len() / channels` frames of output into `out`; returns the frame count.
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let frames = (out.len() / self.channels).min(self.available());
        let n = frames * self.channels;
        out[..n].copy_from_slice(&self.output[..n]);
        self.output.drain(..n);
        frames
    }

    /// Reads all the output there is, appending it to `out`; returns the frame count.
    pub fn read_all(&mut self, out: &mut Vec<f32>) -> usize {
        let frames = self.available();
        out.extend_from_slice(&self.output);
        self.output.clear();
        frames
    }

    /// Turns all buffered input into output, as at the end of the audio. The output gets as many
    /// frames as the input calls for at its speed; nothing more is added.
    pub fn flush(&mut self) {
        let remaining = self.pending_input();
        if remaining > 0 {
            let expected = self.available() + (remaining as f64 / self.speed + 0.5) as usize;
            // Silence pushes the last real frames through the look-ahead; the extra output it makes
            // is cut off below.
            let silence = 2 * self.max_required;
            self.input.resize(self.input.len() + silence * self.channels, 0.0);
            self.input_play_time += silence as f64 * self.sample_period / self.speed;
            self.process();
            if self.available() > expected {
                self.output.truncate(expected * self.channels);
            }
        }
        self.input.clear();
        self.input_play_time = 0.0;
        self.time_error = 0.0;
    }

    /// Drops all input and output, as after a seek. The speed stays.
    pub fn clear(&mut self) {
        self.input.clear();
        self.output.clear();
        self.input_play_time = 0.0;
        self.time_error = 0.0;
        self.prev_period = 0;
        self.prev_min_diff = 0.0;
    }

    fn process(&mut self) {
        let frames = self.pending_input();
        if frames == 0 || self.input_play_time <= 0.0 {
            return;
        }
        // The average speed of what is buffered, so a speed change mid-stream takes effect smoothly.
        let local_speed = frames as f64 * self.sample_period / self.input_play_time;
        if local_speed > 1.00001 || local_speed < 0.99999 {
            self.change_speed(local_speed);
        } else {
            self.output.extend_from_slice(&self.input);
            self.remove_input(frames);
        }
    }

    /// Removes processed input, scaling its expected play time to what is left.
    fn remove_input(&mut self, frames: usize) {
        let total = self.pending_input();
        let frames = frames.min(total);
        let remaining = total - frames;
        self.input.drain(..frames * self.channels);
        self.input_play_time = if total > 0 { self.input_play_time * remaining as f64 / total as f64 } else { 0.0 };
    }

    fn change_speed(&mut self, speed: f64) {
        let frames = self.pending_input();
        if frames < self.max_required {
            return;
        }
        let ch = self.channels;
        let mut position = 0usize;
        loop {
            let copying = (speed > 1.0 && speed < 2.0 && self.time_error < 0.0)
                || (speed < 1.0 && speed > 0.5 && self.time_error > 0.0);
            if copying {
                // PICOLA: copy input through unchanged until the play time error is used up.
                let available = frames - position;
                let to_copy = 1.0 - self.time_error * speed / (self.sample_period * (speed - 1.0));
                let n = if to_copy > available as f64 { available } else { (to_copy as usize).max(1) };
                let from = position * ch;
                self.output.extend_from_slice(&self.input[from..from + n * ch]);
                self.time_error += n as f64 * self.sample_period * (speed - 1.0) / speed;
                position += n;
            } else {
                let period = self.find_pitch_period(position, true);
                if speed > 1.0 {
                    let new = self.skip_pitch_period(position, speed, period);
                    position += period + new;
                    if speed < 2.0 {
                        self.time_error += new as f64 * self.sample_period
                            - (period + new) as f64 * self.input_play_time / frames as f64;
                    }
                } else {
                    let new = self.insert_pitch_period(position, speed, period);
                    position += new;
                    if speed > 0.5 {
                        self.time_error += (period + new) as f64 * self.sample_period
                            - new as f64 * self.input_play_time / frames as f64;
                    }
                }
            }
            if position + self.max_required > frames {
                break;
            }
        }
        self.remove_input(position);
    }

    /// Drops a pitch period (below 2x) or part of one (2x and up), cross-fading across the cut.
    /// Returns the output frames made; the input used is `period` more than that.
    fn skip_pitch_period(&mut self, position: usize, speed: f64, period: usize) -> usize {
        let new = if speed >= 2.0 { ((period as f64 / (speed - 1.0)) as usize).max(1) } else { period };
        let ch = self.channels;
        let start = self.output.len();
        self.output.resize(start + new * ch, 0.0);
        let base = position * ch;
        let (down, up) = (base, base + period * ch);
        overlap_add(new, ch, &mut self.output[start..], &self.input[down..], &self.input[up..]);
        new
    }

    /// Repeats a pitch period (above 0.5x) or part of one (0.5x and below), cross-fading across
    /// the seam. Returns the input frames used; the output gets `period` more than that.
    fn insert_pitch_period(&mut self, position: usize, speed: f64, period: usize) -> usize {
        let new = if speed <= 0.5 { ((period as f64 * speed / (1.0 - speed)) as usize).max(1) } else { period };
        let ch = self.channels;
        let base = position * ch;
        self.output.extend_from_slice(&self.input[base..base + period * ch]);
        let start = self.output.len();
        self.output.resize(start + new * ch, 0.0);
        let (down, up) = (base + period * ch, base);
        overlap_add(new, ch, &mut self.output[start..], &self.input[down..], &self.input[up..]);
        new
    }

    /// Finds the pitch period at `position`: first on input down-sampled to about 4 kHz, then
    /// at full rate within a few samples of that. Near the abrupt end of a voiced sound the
    /// previous period can be the better guess, and is kept then.
    fn find_pitch_period(&mut self, position: usize, prefer_new: bool) -> usize {
        let ch = self.channels;
        let skip = self.skip;
        let base = position * ch;
        let (period, min_diff, max_diff) = if ch == 1 && skip == 1 {
            find_period_in_range(&self.input[base..], self.min_period, self.max_period)
        } else {
            self.down_sample(base, skip);
            let found = find_period_in_range(&self.down, self.min_period / skip, self.max_period / skip);
            if skip == 1 {
                found
            } else {
                let rough = found.0 * skip;
                let lo = rough.saturating_sub(skip << 2).max(self.min_period);
                let hi = (rough + (skip << 2)).min(self.max_period);
                if ch == 1 {
                    find_period_in_range(&self.input[base..], lo, hi)
                } else {
                    self.down_sample(base, 1);
                    find_period_in_range(&self.down, lo, hi)
                }
            }
        };
        let chosen = if self.prev_period_better(min_diff, max_diff, prefer_new) { self.prev_period } else { period };
        self.prev_min_diff = min_diff;
        self.prev_period = period;
        chosen
    }

    fn prev_period_better(&self, min_diff: f32, max_diff: f32, prefer_new: bool) -> bool {
        if min_diff < ZERO_DIFF || self.prev_period == 0 {
            return false;
        }
        if prefer_new {
            if max_diff > min_diff * 3.0 {
                return false; // a reasonable match this period
            }
            if min_diff * 2.0 <= self.prev_min_diff * 3.0 {
                return false; // the mismatch is not much greater than last time
            }
        } else if min_diff <= self.prev_min_diff {
            return false;
        }
        true
    }

    /// Averages `skip` frames (and all channels) into each value of the down-sampled buffer.
    fn down_sample(&mut self, base: usize, skip: usize) {
        let values = self.max_required / skip;
        let per = self.channels * skip;
        let scale = 1.0 / per as f32;
        let src = &self.input[base..base + values * per];
        for (d, group) in self.down.iter_mut().zip(src.chunks_exact(per)) {
            *d = group.iter().sum::<f32>() * scale;
        }
    }
}

/// Cross-fades `frames` frames: `ramp_down` fades out while `ramp_up` fades in.
fn overlap_add(frames: usize, channels: usize, out: &mut [f32], ramp_down: &[f32], ramp_up: &[f32]) {
    let n = frames as f32;
    let len = frames * channels;
    let (out, down, up) = (&mut out[..len], &ramp_down[..len], &ramp_up[..len]);
    for (t, ((o, d), u)) in out.chunks_exact_mut(channels).zip(down.chunks_exact(channels)).zip(up.chunks_exact(channels)).enumerate() {
        let w_up = t as f32 / n;
        let w_down = 1.0 - w_up;
        for c in 0..channels {
            o[c] = d[c] * w_down + u[c] * w_up;
        }
    }
}

/// The period in `min..=max` with the smallest average magnitude difference between the
/// signal and itself shifted by the period. Returns it with the smallest and largest average
/// differences found.
fn find_period_in_range(samples: &[f32], min: usize, max: usize) -> (usize, f32, f32) {
    let min = min.max(1);
    let max = max.max(min);
    let mut best = 0usize;
    let mut worst = 255usize;
    let mut min_diff = 1.0f32;
    let mut max_diff = 0.0f32;
    for period in min..=max {
        let diff = abs_diff_sum(&samples[..period], &samples[period..2 * period]);
        if best == 0 || diff * (best as f32) < min_diff * period as f32 {
            min_diff = diff;
            best = period;
        }
        if diff * (worst as f32) > max_diff * period as f32 {
            max_diff = diff;
            worst = period;
        }
    }
    (best, min_diff / best as f32, max_diff / worst as f32)
}

/// Sum of |a[i] - b[i]|, with eight independent sums so the compiler can vectorise it.
fn abs_diff_sum(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    let (ac, ar) = (a.chunks_exact(8), a.chunks_exact(8).remainder());
    let bc = b.chunks_exact(8);
    let br = bc.remainder();
    for (x, y) in ac.zip(bc) {
        for i in 0..8 {
            acc[i] += (x[i] - y[i]).abs();
        }
    }
    let mut sum: f32 = acc.iter().sum();
    for (x, y) in ar.iter().zip(br) {
        sum += (x - y).abs();
    }
    sum
}

/// Changes the speed of a whole buffer of interleaved frames, pitch unchanged. Speed 1.0 returns
/// the input as it is.
pub fn change_speed(samples: &[f32], sample_rate: u32, channels: usize, speed: f64) -> Vec<f32> {
    let channels = channels.max(1);
    let mut sonic = Sonic::new(sample_rate, channels);
    sonic.set_speed(speed);
    let frames = samples.len() / channels;
    let mut out = Vec::with_capacity((frames as f64 / sonic.speed()) as usize * channels + 1024);
    // Fed in pieces so the input buffer stays small.
    for piece in samples[..frames * channels].chunks(4096 * channels) {
        sonic.write(piece);
        sonic.read_all(&mut out);
    }
    sonic.flush();
    sonic.read_all(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_does_not_stall() {
        let mut s = Sonic::new(44_100, 2);
        s.set_speed(2.5);
        let zeros = vec![0.0f32; 44_100 * 2];
        s.write(&zeros);
        s.flush();
        let frames = s.available();
        assert!((frames as i64 - 17_640).abs() < 200, "{frames}");
    }

    #[test]
    fn slowing_down_lengthens() {
        let rate = 22_050;
        let input: Vec<f32> = (0..rate * 2).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let out = change_speed(&input, rate as u32, 1, 0.5);
        let want = input.len() as f64 / 0.5;
        assert!((out.len() as f64 - want).abs() / want < 0.02, "{} vs {want}", out.len());
    }
}
