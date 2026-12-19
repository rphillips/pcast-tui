//! Audio output through a PulseAudio server, which on most current systems
//! is PipeWire. The client speaks the protocol itself, so no C library is
//! needed.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use anyhow::Context as _;
use futures::executor::block_on;
use pulseaudio::protocol::{
    ChannelMap, PlaybackStreamParams, Prop, Props, SampleFormat, SampleSpec, stream,
};
use pulseaudio::{Client, PlaybackSource, PlaybackStream};

use super::output::Output;
use super::pipe::{CHANNELS, Pipe};

const FRAME_BYTES: usize = CHANNELS * size_of::<f32>();

/// How much audio the server buffers: enough that a busy system doesn't
/// cause dropouts.
const LATENCY_MS: u32 = 500;

pub struct PulseOutput {
    stream: PlaybackStream,
    _client: Client,
}

/// Fails if there's no audio server to connect to.
pub fn check() -> anyhow::Result<()> {
    pulseaudio::socket_path_from_env().context(
        "the native audio backend needs PulseAudio or PipeWire, and neither is running; \
         try --audio mpv",
    )?;
    Ok(())
}

/// The server converts any sample rate to the device's.
pub fn required_rate() -> Option<u32> {
    None
}

pub fn open(rate: u32, paused: bool, pipe: Arc<Pipe>) -> anyhow::Result<Box<dyn Output>> {
    let client = Client::from_env(c"pcast-tui").context("couldn't connect to the audio server")?;

    let mut props = Props::new();
    props.set(Prop::MediaName, c"Podcast");
    props.set(Prop::MediaRole, c"music");
    let params = PlaybackStreamParams {
        sample_spec: SampleSpec {
            format: SampleFormat::Float32Le,
            channels: CHANNELS as u8,
            sample_rate: rate,
        },
        channel_map: ChannelMap::stereo(),
        buffer_attr: stream::BufferAttr {
            target_length: rate * LATENCY_MS / 1000 * FRAME_BYTES as u32,
            ..Default::default()
        },
        flags: stream::StreamFlags {
            start_corked: paused,
            ..Default::default()
        },
        props,
        ..Default::default()
    };
    let source = Source {
        pipe,
        samples: Vec::new(),
    };
    let stream = block_on(client.create_playback_stream(params, source))
        .context("the audio server refused the stream")?;
    Ok(Box::new(PulseOutput {
        stream,
        _client: client,
    }))
}

impl Output for PulseOutput {
    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        if paused {
            block_on(self.stream.cork())?;
        } else {
            block_on(self.stream.uncork())?;
        }
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        block_on(self.stream.flush())?;
        Ok(())
    }

    fn latency_frames(&self) -> u64 {
        u64::from(self.stream.buffer_attr().target_length) / FRAME_BYTES as u64
    }
}

/// Feeds the pipe to the client's connection thread, which drops this when
/// the stream or the connection ends.
struct Source {
    pipe: Arc<Pipe>,
    samples: Vec<f32>,
}

impl PlaybackSource for Source {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<usize> {
        let this = &mut *self;
        let frames = buf.len() / FRAME_BYTES;
        if frames == 0 {
            return Poll::Pending; // asked again along with the next request
        }
        this.samples.resize(frames * CHANNELS, 0.0);
        this.pipe.poll_fill(cx, &mut this.samples).map(|n| {
            for (bytes, sample) in buf
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&this.samples[..n])
            {
                bytes.copy_from_slice(&sample.to_le_bytes());
            }
            n * size_of::<f32>()
        })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // Makes no difference if playback was ending anyway.
        self.pipe
            .output_lost("lost the connection to the audio server");
    }
}
