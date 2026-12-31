//! Samples: the formats clients send and take, changing the rate, and keeping within full scale.
//! Inside the server a frame is always left and right as f32, where 1.0 is full scale.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "a sample is rounded to its format, and rates and positions are small"
)]

use pulseaudio::protocol::{SampleFormat, SampleSpec};
use std::collections::VecDeque;
use std::f64::consts::PI;

pub type Frame = [f32; 2];

/// The most channels a client's stream may have, and the most bytes a sample.
const CHANNELS: usize = 8;
const WIDEST: usize = 4;

/// Whether the server can carry a stream like this. The crate knows more formats (a-law, big
/// endian), which none of the programs it's for asks for.
pub fn supported(spec: &SampleSpec) -> bool {
    use SampleFormat::{Float32Le, S16Le, S24In32Le, S24Le, S32Le, U8};
    matches!(spec.format, U8 | S16Le | S24Le | S24In32Le | S32Le | Float32Le)
        && (1..=CHANNELS).contains(&usize::from(spec.channels))
        && (4_000..=192_000).contains(&spec.sample_rate)
}

pub fn frame_len(spec: &SampleSpec) -> usize {
    spec.format.bytes_per_sample() * usize::from(spec.channels)
}

/// How many frames so many milliseconds are: at least one.
pub fn frames(ms: usize, rate: u32) -> usize {
    (rate as usize * ms / 1000).max(1)
}

/// The same in a stream's bytes.
pub fn span(ms: usize, spec: &SampleSpec) -> usize {
    frames(ms, spec.sample_rate) * frame_len(spec)
}

/// How many microseconds so many frames last.
pub fn micros(frames: usize, rate: u32) -> u64 {
    frames as u64 * 1_000_000 / u64::from(rate.max(1))
}

pub fn seconds(bytes: u64, spec: &SampleSpec) -> f64 {
    bytes as f64 / (frame_len(spec) as f64 * f64::from(spec.sample_rate))
}

/// Takes the next frame off a stream's bytes; None when there's no whole one. Channels past the
/// second are left out.
pub fn decode(spec: &SampleSpec, bytes: &mut VecDeque<u8>) -> Option<Frame> {
    let (len, width) = (frame_len(spec), spec.format.bytes_per_sample());
    if bytes.len() < len {
        return None;
    }
    let mut frame = [0; CHANNELS * WIDEST];
    for (to, from) in frame.iter_mut().zip(bytes.drain(..len)) {
        *to = from;
    }
    let left = sample(spec.format, &frame);
    let right = if spec.channels > 1 { sample(spec.format, &frame[width..]) } else { left };
    Some([left, right])
}

fn sample(format: SampleFormat, b: &[u8]) -> f32 {
    match format {
        SampleFormat::U8 => (f32::from(b[0]) - 128.0) / 128.0,
        SampleFormat::S16Le => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0,
        // Shifted up to the top of 32 bits, which leaves out what a 32-bit word has above them.
        SampleFormat::S24Le | SampleFormat::S24In32Le => {
            i32::from_le_bytes([0, b[0], b[1], b[2]]) as f32 / 2_147_483_648.0
        }
        SampleFormat::S32Le => {
            i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0
        }
        // A client's floats can be anything, and one stream's mustn't silence the others it's
        // mixed with.
        SampleFormat::Float32Le => match f32::from_le_bytes([b[0], b[1], b[2], b[3]]) {
            v if v.is_finite() => v.clamp(-4.0, 4.0),
            _ => 0.0,
        },
        _ => 0.0,
    }
}

/// Adds one frame of the microphone to `out`, the same in every channel.
pub fn encode(spec: &SampleSpec, v: f32, out: &mut Vec<u8>) {
    let v = v.clamp(-1.0, 1.0);
    let wide = (f64::from(v) * 2_147_483_647.0) as i32;
    for _ in 0..spec.channels {
        match spec.format {
            SampleFormat::U8 => out.push((v * 127.0 + 128.0) as u8),
            SampleFormat::S16Le => out.extend(((v * 32_767.0) as i16).to_le_bytes()),
            SampleFormat::S24Le => out.extend(&wide.to_le_bytes()[1..]),
            SampleFormat::S24In32Le => out.extend((wide >> 8).to_le_bytes()),
            SampleFormat::S32Le => out.extend(wide.to_le_bytes()),
            _ => out.extend(v.to_le_bytes()),
        }
    }
}

/// Turns the sound down while it's over full scale, and slowly up again, rather than cut the tops
/// off its waves, which crackles. A microphone can go over full scale.
pub struct Limiter {
    gain: f32,
    /// The loudest sample so far, before turning it down.
    pub loudest: f32,
}

impl Limiter {
    pub fn new() -> Self {
        Self { gain: 1.0, loudest: 0.0 }
    }

    pub fn frame(&mut self, frame: Frame) -> Frame {
        // A client's floats can be anything.
        let frame = frame.map(|v| if v.is_finite() { v } else { 0.0 });
        let peak = frame[0].abs().max(frame[1].abs());
        self.loudest = self.loudest.max(peak);
        // Most of the way back in a fifth of a second at 48 kHz.
        self.gain += (1.0 - self.gain) * 0.0002;
        if peak * self.gain > 1.0 {
            self.gain = 1.0 / peak;
        }
        frame.map(|v| (v * self.gain).clamp(-1.0, 1.0))
    }
}

/// Changes the rate of a stream as it comes, with a windowed sinc.
pub struct Resampler {
    step: f64,
    cutoff: f64,
    /// How many frames either side of a point go into it; none when the rates are the same.
    half: usize,
    at: f64,
    frames: VecDeque<Frame>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let ratio = f64::from(to) / f64::from(from);
        let (cutoff, half) = if from == to {
            (1.0, 0)
        } else {
            // A little under half the lower rate, for the filter's slope.
            let cutoff = ratio.min(1.0) * 0.94;
            (cutoff, (16.0 / cutoff).ceil() as usize)
        };
        let frames = vec![[0.0; 2]; half].into();
        Self { step: 1.0 / ratio, cutoff, half, at: half as f64, frames }
    }

    pub fn push(&mut self, frame: Frame) {
        self.frames.push_back(frame);
    }

    /// The next frame at the new rate, or None until more is pushed.
    pub fn pull(&mut self) -> Option<Frame> {
        let first = self.at as usize;
        if self.frames.len() <= first + self.half {
            return None;
        }
        let out = if self.half == 0 { self.frames[first] } else { self.around(first) };
        self.at += self.step;
        while self.at >= self.half as f64 + 1.0 && self.frames.pop_front().is_some() {
            self.at -= 1.0;
        }
        Some(out)
    }

    fn around(&self, first: usize) -> Frame {
        let mut sum = [0.0; 2];
        for k in first + 1 - self.half..=first + self.half {
            let x = k as f64 - self.at;
            let window = 0.5 + 0.5 * (PI * x / self.half as f64).cos();
            let a = PI * x * self.cutoff;
            let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
            let weight = sinc * window * self.cutoff;
            for (sum, v) in sum.iter_mut().zip(self.frames[k]) {
                *sum += weight * f64::from(v);
            }
        }
        sum.map(|v| v as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(format: SampleFormat, channels: u8) -> SampleSpec {
        SampleSpec { format, channels, sample_rate: 48_000 }
    }

    #[test]
    fn impossible_floats_are_silence_and_huge_ones_are_cut() {
        for (given, got) in
            [(f32::NAN, 0.0), (f32::INFINITY, 0.0), (1e30, 4.0), (-1e30, -4.0), (1.5, 1.5)]
        {
            let mut bytes = given.to_le_bytes().into();
            assert_eq!(decode(&spec(SampleFormat::Float32Le, 1), &mut bytes), Some([got; 2]));
        }
    }

    #[test]
    fn every_format_carries_a_sample_there_and_back() {
        use SampleFormat::{Float32Le, S16Le, S24In32Le, S24Le, S32Le, U8};
        for format in [U8, S16Le, S24Le, S24In32Le, S32Le, Float32Le] {
            for channels in [1, 2, 8] {
                let spec = spec(format, channels);
                assert!(supported(&spec));
                for v in [-1.0, -0.25, 0.0, 0.5, 1.0] {
                    let mut bytes = Vec::new();
                    encode(&spec, v, &mut bytes);
                    assert_eq!(bytes.len(), frame_len(&spec), "{format:?}");
                    let [left, right] = decode(&spec, &mut bytes.into()).unwrap();
                    assert!((left - v).abs() < 0.01 && left == right, "{format:?}: {v} to {left}");
                }
            }
        }
        assert!(!supported(&spec(SampleFormat::Alaw, 1)));
        assert!(!supported(&spec(S16Le, 0)));
        assert!(!supported(&spec(S16Le, 9)));
    }

    #[test]
    fn part_of_a_frame_waits_for_the_rest() {
        let mut bytes = VecDeque::from([0, 0, 0]);
        assert_eq!(decode(&spec(SampleFormat::S16Le, 2), &mut bytes), None);
        assert_eq!(bytes.len(), 3);
    }

    #[test]
    fn sound_over_full_scale_is_turned_down_and_comes_back() {
        let mut limiter = Limiter::new();
        assert_eq!(limiter.frame([0.5, -1.0]), [0.5, -1.0]);
        assert_eq!(limiter.frame([2.0, 1.0]), [1.0, 0.5], "both sides by the same");
        assert!(limiter.frame([1.0, 1.0])[0] < 0.51, "not cut at once back to full");
        for _ in 0..48_000 {
            limiter.frame([0.0; 2]);
        }
        assert!(limiter.frame([0.5; 2])[0] > 0.499);
        assert_eq!(limiter.loudest, 2.0);
        assert_eq!(limiter.frame([f32::NAN, f32::INFINITY]), [0.0; 2]);
    }

    #[test]
    fn a_tone_keeps_its_pitch_length_and_level_at_another_rate() {
        for (from, to) in [(48_000, 16_000), (24_000, 48_000), (44_100, 48_000), (48_000, 48_000)] {
            let mut resampler = Resampler::new(from, to);
            let mut out = Vec::new();
            for n in 0..from {
                let v = (f64::from(n) * 440.0 / f64::from(from) * PI * 2.0).sin() * 0.5;
                resampler.push([v as f32, 0.0]);
                while let Some([left, right]) = resampler.pull() {
                    assert_eq!(right, 0.0);
                    out.push(left);
                }
            }
            assert!(out.len().abs_diff(to as usize) < 50, "{from} to {to}: {}", out.len());
            // Past the start, where the filter still reaches into the silence before it.
            let out = &out[200..];
            let rises: Vec<_> =
                (1..out.len()).filter(|&i| out[i - 1] < 0.0 && out[i] >= 0.0).collect();
            let (first, last) = (rises[0], rises[rises.len() - 1]);
            let pitch = (rises.len() - 1) as f64 * f64::from(to) / (last - first) as f64;
            assert!((pitch - 440.0).abs() < 1.0, "{from} to {to}: {pitch} Hz");
            let loudest = out.iter().fold(0.0f32, |a, v| a.max(v.abs()));
            assert!((loudest - 0.5).abs() < 0.01, "{from} to {to}: {loudest}");
        }
    }
}
