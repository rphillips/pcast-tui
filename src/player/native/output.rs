//! Where decoded audio goes: the platform's audio system.

use std::sync::Arc;

use super::pipe::Pipe;

#[cfg(any(windows, target_os = "macos"))]
pub use super::output_cpal::{check, open, required_rate};
#[cfg(target_os = "linux")]
pub use super::output_pulse::{check, open, required_rate};

/// An open audio stream that plays what it pulls from a `Pipe`. Dropping it
/// stops the sound.
pub trait Output {
    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()>;
    /// Drop the audio it has taken but not played. An output that buffers
    /// next to nothing needn't bother.
    fn flush(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    /// Roughly how many frames it has taken from the pipe but not played.
    fn latency_frames(&self) -> u64;
}

/// Opens an output for stereo audio at a sample rate, optionally paused.
pub type Open = fn(rate: u32, paused: bool, pipe: Arc<Pipe>) -> anyhow::Result<Box<dyn Output>>;
