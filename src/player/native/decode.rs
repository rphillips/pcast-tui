//! Decoding an audio file to stereo samples at one sample rate.

use anyhow::{Context, bail};
use symphonia::core::codecs::audio::well_known::CODEC_ID_MP3;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use super::pipe::CHANNELS;
use super::resample::Resampler;

/// More bytes per second than any MP3 has (320 kbit/s), with some slack.
const MAX_MP3_BYTE_RATE: f64 = 44_000.0;
/// Read through skips ahead of up to this many seconds. That takes little
/// data, and unlike seeking it's exact for any file.
const MAX_READ_THROUGH: f64 = 45.0;

/// Where `Decoder::go_to` ended up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Arrived {
    /// At the place asked for, or `start` at least.
    There,
    /// That's past the end of the file.
    AtEnd,
    /// It can't go back: the file has to be opened again.
    CannotGoBack,
}

pub struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    params: AudioCodecParameters,
    track_id: u32,
    time_base: Option<TimeBase>,
    /// Packets that end by this time (in seconds) are skipped.
    skip_until: f64,
    /// Packets in a row that wouldn't decode.
    failures: u32,
    converter: Option<Converter>,
    decoded: Vec<f32>,
    /// Where the last packet read ends, in seconds.
    read_to: f64,
    /// The first audio after opening or seeking, already decoded.
    first: Vec<f32>,
    start: f64,
    duration: Option<f64>,
}

impl Decoder {
    /// Open a file and go to `start_at` seconds. Returns `None` if that's
    /// past the end. The audio comes out at `rate`, or else the file's own.
    pub fn open(
        source: Box<dyn MediaSource>,
        hint: &Hint,
        start_at: f64,
        rate: Option<u32>,
    ) -> anyhow::Result<Option<Self>> {
        let len = source.byte_len();
        let stream = MediaSourceStream::new(source, Default::default());
        let format = symphonia::default::get_probe()
            .probe(
                hint,
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|err| match err {
                Error::IoError(err) if err.kind() != std::io::ErrorKind::UnexpectedEof => {
                    anyhow::Error::new(err)
                }
                _ => anyhow::anyhow!("not an audio format this player knows; try --audio mpv"),
            })?;

        let track = format
            .default_track(TrackType::Audio)
            .context("the file has no audio")?;
        let (track_id, time_base, params) = (track.id, track.time_base, audio_params(track)?);
        let duration = track
            .duration
            .zip(track.time_base)
            .map(|(d, tb)| tb.calc_duration_saturating(d).as_secs_f64());

        let mp3 = params.codec == CODEC_ID_MP3;

        let mut this = Self {
            decoder: make_decoder(&params)?,
            format,
            params,
            track_id,
            time_base,
            skip_until: 0.0,
            failures: 0,
            converter: rate.map(Converter::new),
            decoded: Vec::new(),
            read_to: 0.0,
            first: Vec::new(),
            start: 0.0,
            duration: duration.filter(|&d| d > 0.0 && !too_short(d, len, mp3)),
        };
        if start_at > 0.0 {
            this.seek(start_at)?;
        }

        // This also makes sure that the file can be played, and finds out
        // its sample rate.
        if this.find_start(start_at)? {
            Ok(Some(this))
        } else if start_at > 0.0 {
            Ok(None)
        } else {
            bail!("the file has no playable audio")
        }
    }

    /// Continue from `to` seconds instead.
    pub fn go_to(&mut self, to: f64) -> anyhow::Result<Arrived> {
        self.first.clear();
        if let Some(converter) = &mut self.converter {
            converter.resampler = None;
        }
        let ahead = to - self.read_to;
        if (0.0..=MAX_READ_THROUGH).contains(&ahead) {
            self.skip_until = to;
        } else if !self.seek(to)? && ahead < 0.0 {
            return Ok(Arrived::CannotGoBack);
        }
        Ok(if self.find_start(to)? {
            Arrived::There
        } else {
            Arrived::AtEnd
        })
    }

    /// Decode the first audio from `at` on. Returns false if there's none.
    fn find_start(&mut self, at: f64) -> anyhow::Result<bool> {
        let mut first = Vec::new();
        let Some(time) = self.decode_next(&mut first)? else {
            return Ok(false);
        };
        self.start = time.unwrap_or(at).max(0.0);
        // The packet may begin a little before.
        let early = (at - self.start) * f64::from(self.rate());
        let early = early.round() as usize * CHANNELS;
        if early < first.len() {
            first.drain(..early);
            self.start = self.start.max(at);
        }
        self.first = first;
        Ok(true)
    }

    /// Where playback picks up, in seconds.
    pub fn start(&self) -> f64 {
        self.start
    }

    /// Length of the file in seconds, if it says.
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    /// Sample rate of the audio `next` gives.
    pub fn rate(&self) -> u32 {
        self.converter.as_ref().map_or(0, |c| c.rate)
    }

    /// Replace `out` with the next piece of audio. Returns false at the end.
    pub fn next(&mut self, out: &mut Vec<f32>) -> anyhow::Result<bool> {
        out.clear();
        if !self.first.is_empty() {
            std::mem::swap(out, &mut self.first);
            return Ok(true);
        }
        if self.decode_next(out)?.is_some() {
            return Ok(true);
        }
        if let Some(converter) = &mut self.converter {
            converter.finish(out);
        }
        Ok(!out.is_empty())
    }

    /// Move to about `secs`, so that what's decoded next is from there on.
    /// Returns false if the file or server can't do it.
    fn seek(&mut self, secs: f64) -> anyhow::Result<bool> {
        self.skip_until = secs;
        let to = SeekTo::Time {
            time: Time::try_from_secs_f64(secs).context("bad position")?,
            track_id: Some(self.track_id),
        };
        // Coarse: an accurate MP3 seek reads everything before it.
        match self.format.seek(SeekMode::Coarse, to) {
            Ok(_) => {
                self.decoder.reset();
                Ok(true)
            }
            Err(Error::IoError(err)) if err.kind() != std::io::ErrorKind::UnexpectedEof => {
                Err(err.into())
            }
            Err(_) => Ok(false),
        }
    }

    /// Append the next decodable audio to `out`. Returns its time, if
    /// known, or `None` at the end of the file.
    fn decode_next(&mut self, out: &mut Vec<f32>) -> anyhow::Result<Option<Option<f64>>> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                // Cut short: play what there is.
                Err(Error::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(Error::ResetRequired) => {
                    self.reset_track()?;
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            // Not `block_dur`, which is wrong past the duration in the header.
            let end = self.secs(packet.pts.checked_add(packet.dur));
            self.read_to = end.unwrap_or(self.read_to);
            if self.skip_until > 0.0 && end.is_some_and(|end| end <= self.skip_until) {
                continue;
            }
            let time = self.secs(Some(packet.pts));
            if self.decode(&packet, out)? {
                self.skip_until = 0.0;
                return Ok(Some(time));
            }
        }
    }

    /// Returns false if the packet held no usable audio.
    fn decode(&mut self, packet: &Packet, out: &mut Vec<f32>) -> anyhow::Result<bool> {
        let audio = match self.decoder.decode(packet) {
            Ok(audio) => audio,
            Err(Error::DecodeError(_) | Error::IoError(_)) => {
                // Damaged audio gets skipped. But inserted ads can switch
                // sample rate or channels midway, which the MP3 decoder
                // only accepts afresh.
                self.failures += 1;
                if self.failures.is_multiple_of(2) {
                    self.decoder = make_decoder(&self.params)?;
                }
                return Ok(false);
            }
            Err(err) => return Err(err.into()),
        };
        self.failures = 0;
        if audio.frames() == 0 {
            return Ok(false);
        }
        let (rate, channels) = (audio.spec().rate(), audio.num_planes());
        audio.copy_to_vec_interleaved(&mut self.decoded);
        self.converter
            .get_or_insert_with(|| Converter::new(rate))
            .convert(&self.decoded, channels, rate, out);
        Ok(true)
    }

    /// The stream changed tracks (chained Ogg files do).
    fn reset_track(&mut self) -> anyhow::Result<()> {
        let track = self
            .format
            .default_track(TrackType::Audio)
            .context("the audio stopped partway")?;
        self.params = audio_params(track)?;
        self.track_id = track.id;
        self.time_base = track.time_base;
        self.decoder = make_decoder(&self.params)?;
        Ok(())
    }

    fn secs(&self, ts: Option<Timestamp>) -> Option<f64> {
        Some(self.time_base?.calc_time(ts?)?.as_secs_f64())
    }
}

fn audio_params(track: &Track) -> anyhow::Result<AudioCodecParameters> {
    track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .cloned()
        .context("the file has no audio")
}

/// Ads stitched in front of an episode can bring their own header, with a
/// duration that covers only the ad.
fn too_short(duration: f64, len: Option<u64>, mp3: bool) -> bool {
    mp3 && len.is_some_and(|len| len as f64 / duration > MAX_MP3_BYTE_RATE)
}

fn make_decoder(params: &AudioCodecParameters) -> anyhow::Result<Box<dyn AudioDecoder>> {
    // Gapless playback would cut the file off at the duration its header
    // gives, which can't be trusted (see `too_short`).
    let options = AudioDecoderOptions::default().gapless(false);
    symphonia::default::get_codecs()
        .make_audio_decoder(params, &options)
        .map_err(|err| match err {
            Error::Unsupported(_) => {
                anyhow::anyhow!("not an audio codec this player knows; try --audio mpv")
            }
            err => err.into(),
        })
}

/// Turns audio of any channel count and rate into stereo at `rate`.
struct Converter {
    rate: u32,
    /// Set while the audio is at another rate.
    resampler: Option<Resampler>,
}

impl Converter {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            resampler: None,
        }
    }

    fn convert(&mut self, input: &[f32], channels: usize, rate: u32, out: &mut Vec<f32>) {
        let frames = input.chunks_exact(channels).map(to_stereo);
        // Files can change rate partway.
        if self.resampler.as_ref().is_some_and(|r| r.from() != rate) {
            self.finish(out);
        }
        if rate == self.rate {
            out.extend(frames.flatten());
            return;
        }
        if self.resampler.is_none() {
            self.resampler = Some(Resampler::new(rate, self.rate));
        }
        if let Some(resampler) = &mut self.resampler {
            resampler.process(frames, out);
        }
    }

    /// Append what the resampler has held back.
    fn finish(&mut self, out: &mut Vec<f32>) {
        if let Some(resampler) = self.resampler.take() {
            resampler.finish(out);
        }
    }
}

fn to_stereo(frame: &[f32]) -> [f32; CHANNELS] {
    match *frame {
        [mono] => [mono, mono],
        [left, right] => [left, right],
        // Front left, front right, center, then surrounds: keep the voices.
        [left, right, center, ..] => [left, right].map(|side| (side + center * 0.7) / 1.7),
        [] => [0.0; CHANNELS],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_to_stereo() {
        assert_eq!(to_stereo(&[0.5]), [0.5, 0.5]);
        assert_eq!(to_stereo(&[0.1, 0.2]), [0.1, 0.2]);
        let [left, right] = to_stereo(&[0.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
        assert!(left > 0.4 && left < 0.42 && (right - 1.0).abs() < 1e-6);
    }

    /// `n` silent MPEG audio frames, each `size` bytes.
    fn mp3_frames(header: [u8; 4], size: usize, n: usize) -> Vec<u8> {
        let mut frame = header.to_vec();
        frame.resize(size, 0);
        frame.repeat(n)
    }

    /// An ad with its own header, then the episode, then an ad in another
    /// format: all of it has to play.
    #[test]
    fn plays_all_of_a_stitched_mp3() {
        let stereo = [0xff, 0xfb, 0x90, 0x00]; // 44.1 kHz, 128 kbit/s
        let mono = [0xff, 0xf3, 0x80, 0xc0]; // 22.05 kHz, 64 kbit/s
        let mut file = mp3_frames(stereo, 417, 1);
        file[36..40].copy_from_slice(b"Info");
        file[43] = 1; // what follows is the number of frames
        file[47] = 38; // one second
        file.extend(mp3_frames(stereo, 417, 38 * 4));
        file.extend(mp3_frames(mono, 208, 38 * 2));

        for (start_at, rate) in [
            (0.0, None),
            (3.0, None),
            (0.0, Some(48000)),
            (3.0, Some(48000)),
        ] {
            let source = Box::new(std::io::Cursor::new(file.clone()));
            let mut decoder = Decoder::open(source, &Hint::new(), start_at, rate)
                .unwrap()
                .unwrap();
            assert_eq!(decoder.duration(), None);
            let rate = rate.unwrap_or(44100);
            assert_eq!(decoder.rate(), rate);
            assert!(
                (decoder.start() - start_at).abs() < 0.1,
                "{} for {start_at}",
                decoder.start()
            );
            let (mut frames, mut out) = (0, Vec::new());
            while decoder.next(&mut out).unwrap() {
                frames += out.len() / CHANNELS;
            }
            let secs = decoder.start() + frames as f64 / f64::from(rate);
            assert!((secs - 6.0).abs() < 0.2, "{secs}");
        }
    }

    #[test]
    fn goes_to_other_places() {
        let stereo = [0xff, 0xfb, 0x90, 0x00];
        let file = mp3_frames(stereo, 417, 38 * 200); // 198.5 seconds
        let source = Box::new(std::io::Cursor::new(file));
        let mut decoder = Decoder::open(source, &Hint::new(), 0.0, None)
            .unwrap()
            .unwrap();
        let mut out = Vec::new();
        // Read on, seek ahead, seek back, and to the start.
        for to in [30.0, 150.0, 140.0, 0.0] {
            assert_eq!(decoder.go_to(to).unwrap(), Arrived::There);
            assert!((decoder.start() - to).abs() < 0.1, "{}", decoder.start());
            assert!(decoder.next(&mut out).unwrap() && !out.is_empty());
        }
        assert_eq!(decoder.go_to(500.0).unwrap(), Arrived::AtEnd);
        assert_eq!(decoder.go_to(10.0).unwrap(), Arrived::There);
    }

    #[test]
    fn converts_a_changed_sample_rate() {
        let mut converter = Converter::new(44100);
        let mut out = Vec::new();
        converter.convert(&[0.25; 441], 1, 44100, &mut out);
        assert_eq!(out.len(), 441 * 2);

        // A second of half-rate mono in uneven pieces is a second of output.
        out.clear();
        for piece in [0.25f32; 22050].chunks(1000) {
            converter.convert(piece, 1, 22050, &mut out);
        }
        assert!((out.len() as i64 / 2 - 44100).abs() < 100, "{}", out.len());
        let settled = &out[200 * CHANNELS..];
        assert!(settled.iter().all(|&s| (s - 0.25).abs() < 1e-3));
    }
}
