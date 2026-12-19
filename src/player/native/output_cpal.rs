//! Audio output through the operating system's audio API: WASAPI on Windows,
//! Core Audio on macOS.

use std::sync::Arc;

use anyhow::Context as _;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, ErrorKind, StreamConfig};

use super::output::Output;
use super::pipe::{CHANNELS, Pipe};

pub struct CpalOutput {
    stream: cpal::Stream,
    rate: u32,
}

/// The device is looked up on each play, since it can come and go.
pub fn check() -> anyhow::Result<()> {
    Ok(())
}

/// The sample rate audio must have, if not any will do.
pub fn required_rate() -> Option<u32> {
    // Windows converts what we give it. On macOS, cpal would instead switch
    // the device itself to our rate, for every app using it.
    if !cfg!(target_os = "macos") {
        return None;
    }
    let device = cpal::default_host().default_output_device()?;
    Some(device.default_output_config().ok()?.sample_rate())
}

pub fn open(rate: u32, paused: bool, pipe: Arc<Pipe>) -> anyhow::Result<Box<dyn Output>> {
    let device = cpal::default_host()
        .default_output_device()
        .context("no audio output device")?;
    let config = StreamConfig {
        channels: CHANNELS as u16,
        sample_rate: rate,
        buffer_size: BufferSize::Default,
    };
    let errors = pipe.clone();
    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| pipe.fill(out),
            move |err: cpal::Error| match err.kind() {
                // The stream carries on after these.
                ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => {}
                _ => errors.output_lost(err.to_string()),
            },
            None,
        )
        .context("couldn't open the audio device")?;
    if !paused {
        stream.play().context("couldn't start the audio device")?;
    }
    Ok(Box::new(CpalOutput { stream, rate }))
}

impl Output for CpalOutput {
    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        if paused {
            self.stream.pause()?;
        } else {
            self.stream.play()?;
        }
        Ok(())
    }

    fn latency_frames(&self) -> u64 {
        // Buffers are a few tens of milliseconds at most.
        u64::from(self.rate) / 20
    }
}
