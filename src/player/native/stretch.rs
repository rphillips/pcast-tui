//! Plays audio faster or slower without changing its pitch, with Sonic, an
//! algorithm made for speech.

use libsonic::SonicStream;

use super::pipe::CHANNELS;

/// Sonic works on pitch periods, of which this is the lowest it looks for.
const MIN_PITCH_HZ: u32 = 65;

pub struct Stretcher {
    stream: SonicStream,
    speed: f64,
    /// About how many input frames it holds back, waiting for more.
    waiting: f64,
    finished: bool,
}

impl Stretcher {
    /// Returns `None` if it can't handle the sample rate.
    pub fn new(rate: u32, speed: f64) -> Option<Self> {
        let mut stream = SonicStream::new(rate, CHANNELS as u32).ok()?;
        stream.set_speed(speed as f32);
        Some(Self {
            stream,
            speed,
            // Up to two periods; one on average.
            waiting: f64::from(rate / MIN_PITCH_HZ),
            finished: false,
        })
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
        self.stream.set_speed(speed as f32);
    }

    pub fn write(&mut self, samples: &[f32]) {
        self.stream.write_f32(samples);
    }

    /// No more audio is coming: let go of what's held back.
    pub fn finish(&mut self) {
        if !self.finished {
            self.finished = true;
            self.stream.flush();
        }
    }

    /// Frames ready to be read.
    pub fn available(&self) -> usize {
        self.stream.available_frames()
    }

    /// Move what's ready into `out`. Returns how many samples that was.
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let samples = self.stream.read_f32(out.len() / CHANNELS);
        out[..samples.len()].copy_from_slice(&samples);
        samples.len()
    }

    /// Everything written has been read.
    pub fn is_drained(&self) -> bool {
        self.finished && self.available() == 0
    }

    /// About how many input frames haven't been read yet. Comparing totals
    /// of input and output instead would drift, as the speed isn't exact.
    pub fn held(&self) -> f64 {
        let waiting = if self.finished { 0.0 } else { self.waiting };
        self.available() as f64 * self.speed + waiting
    }
}
