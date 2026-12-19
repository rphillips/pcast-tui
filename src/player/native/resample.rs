//! Sample rate conversion of stereo audio.

use super::pipe::CHANNELS;

/// Input frames on each side of an output frame that contribute to it, when
/// not reducing the rate (which takes proportionally more).
const HALF_WIDTH: f64 = 24.0;
/// Precomputed filter points per input frame; between them it interpolates.
const STEPS: usize = 256;
/// Where the filter cuts off, as a fraction of the highest frequency the
/// lower of the two rates can carry.
const CUTOFF: f64 = 0.94;

/// Converts by windowed-sinc interpolation, which unlike simpler methods
/// doesn't add audible distortion.
pub struct Resampler {
    from: u32,
    /// Input frames per output frame.
    step: f64,
    /// One side of the (symmetric) filter, `STEPS` points per input frame.
    filter: Vec<f32>,
    /// Frames on each side of an output frame that the filter spans.
    reach: usize,
    /// Input not yet done with.
    input: Vec<[f32; CHANNELS]>,
    /// Where in `input` the next output frame lies.
    pos: f64,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let step = f64::from(from) / f64::from(to);
        let cutoff = CUTOFF * (1.0 / step).min(1.0);
        let half_width = HALF_WIDTH / (1.0 / step).min(1.0);
        let reach = half_width.ceil() as usize;
        let filter = (0..=reach * STEPS + 1)
            .map(|i| {
                let x = i as f64 / STEPS as f64;
                (cutoff * sinc(cutoff * x) * window(x / half_width)) as f32
            })
            .collect();
        Self {
            from,
            step,
            filter,
            reach,
            // Silence before the start.
            input: vec![[0.0; CHANNELS]; reach],
            pos: reach as f64,
        }
    }

    /// The rate this converts from.
    pub fn from(&self) -> u32 {
        self.from
    }

    /// Append `frames`, converted, to `out`. The last few frames stay
    /// behind until there's more after them, or `finish` is called.
    pub fn process(&mut self, frames: impl Iterator<Item = [f32; CHANNELS]>, out: &mut Vec<f32>) {
        self.input.extend(frames);
        while self.pos as usize + self.reach < self.input.len() {
            out.extend(self.frame_at(self.pos));
            self.pos += self.step;
        }
        let done = (self.pos as usize + 1)
            .saturating_sub(self.reach)
            .min(self.input.len());
        self.input.drain(..done);
        self.pos -= done as f64;
    }

    /// Append what stayed behind, as no more audio is coming.
    pub fn finish(mut self, out: &mut Vec<f32>) {
        let end = self.input.len();
        // Silence after the end.
        self.input.resize(end + self.reach, [0.0; CHANNELS]);
        while self.pos < end as f64 {
            out.extend(self.frame_at(self.pos));
            self.pos += self.step;
        }
    }

    fn frame_at(&self, pos: f64) -> [f32; CHANNELS] {
        let center = pos as usize;
        let first = (center + 1).saturating_sub(self.reach);
        let mut sum = [0.0; CHANNELS];
        for (i, frame) in self.input[first..=center + self.reach].iter().enumerate() {
            let at = ((first + i) as f64 - pos).abs() * STEPS as f64;
            let (index, t) = (at as usize, at.fract() as f32);
            let Some(&[a, b]) = self.filter.get(index..index + 2).and_then(|w| w.as_array()) else {
                continue;
            };
            let weight = a + (b - a) * t;
            for (sum, sample) in sum.iter_mut().zip(frame) {
                *sum += weight * sample;
            }
        }
        sum
    }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        return 1.0;
    }
    let x = x * std::f64::consts::PI;
    x.sin() / x
}

/// A Blackman window over -1..1.
fn window(x: f64) -> f64 {
    if x >= 1.0 {
        return 0.0;
    }
    let x = x * std::f64::consts::PI;
    0.42 + 0.5 * x.cos() + 0.08 * (2.0 * x).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, rate: u32, frame: usize) -> f64 {
        (std::f64::consts::TAU * freq * frame as f64 / f64::from(rate)).sin()
    }

    /// Convert one second of a tone, in uneven pieces.
    fn convert(freq: f64, from: u32, to: u32) -> Vec<[f32; CHANNELS]> {
        let input: Vec<_> = (0..from as usize)
            .map(|i| {
                let sample = tone(freq, from, i) as f32;
                [sample, -sample]
            })
            .collect();
        let mut resampler = Resampler::new(from, to);
        let mut out = Vec::new();
        for (i, piece) in input.chunks(1152).enumerate() {
            let (a, b) = piece.split_at(piece.len() * (i % 5) / 5);
            resampler.process(a.iter().copied(), &mut out);
            resampler.process(b.iter().copied(), &mut out);
        }
        resampler.finish(&mut out);
        out.as_chunks().0.to_vec()
    }

    #[test]
    fn keeps_tones_clean() {
        for (from, to) in [
            (44100, 48000),
            (48000, 44100),
            (22050, 48000),
            (44100, 96000),
        ] {
            for freq in [100.0, 1000.0, 8000.0] {
                let out = convert(freq, from, to);
                // All of it, give or take rounding.
                assert!(out.len().abs_diff(to as usize) <= 1, "{}", out.len());
                // Away from the ends, it's the same tone at the new rate.
                let (mut error, mut count) = (0.0, 0);
                for (i, frame) in out.iter().enumerate().skip(500).take(to as usize / 2) {
                    assert_eq!(frame[0], -frame[1]);
                    error += (f64::from(frame[0]) - tone(freq, to, i)).powi(2);
                    count += 1;
                }
                let db = 10.0 * (2.0 * error / f64::from(count)).log10();
                assert!(
                    db < -70.0,
                    "{from} to {to} at {freq} Hz: {db:.0} dB of error"
                );
            }
        }
    }

    /// A tone the new rate can't carry has to go, not turn into another one.
    #[test]
    fn removes_what_does_not_fit() {
        let out = convert(15000.0, 44100, 22050);
        let peak = out[500..out.len() - 500]
            .iter()
            .fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
        assert!(peak < 0.001, "{peak}");
    }
}
