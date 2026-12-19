//! The buffer between the decoder thread and the audio output, which also
//! carries the playback state they and the control thread share.
//!
//! Samples are interleaved stereo `f32`. The decoder blocks in `push` while
//! the buffer is full; the output pulls with `fill` or `poll_fill`.
//!
//! Skipping within the buffer, which includes audio already played, only
//! moves the point the output takes from. Other skips are handed to the
//! decoder: `push` or `wait_for_seek` tells it where to go, and it calls
//! `begin` once it's there.
//!
//! At speeds other than 1 the output gets its audio through a `Stretcher`.
//! Everything else here counts frames of the episode, as at normal speed.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
#[cfg(any(target_os = "linux", test))]
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use super::stretch::Stretcher;

pub const CHANNELS: usize = 2;

/// How much decoded audio to buffer, in playing time. This is what rides out network stalls.
const BUFFER_SECS: u64 = 15;
/// How much played audio to keep, for skipping back.
const HISTORY_SECS: u64 = 30;
/// Frames to hand the stretcher at a time.
const STRETCH_FRAMES: u64 = 1024;

#[derive(Default)]
pub struct Pipe {
    state: Mutex<State>,
    /// Signalled when the decoder may have something to do.
    decoder: Condvar,
    /// Signalled when anything the control thread cares about changes.
    control: Condvar,
}

/// Frames are counted from where the decoder last began.
struct State {
    samples: VecDeque<f32>,
    /// The frame at the front of `samples`.
    first: u64,
    /// The frame the output takes next.
    next: u64,
    /// The frame the output last began or skipped to.
    origin: u64,
    /// Frames of silence the output has taken after the end.
    trailing: u64,
    /// Frames the output has taken in all.
    total: u64,

    /// The time of frame 0 in the episode, in seconds.
    start: f64,
    /// Frames per second; 0 until the decoder begins.
    rate: u32,
    /// How many frames the output is behind what it has taken.
    latency: u64,
    /// Frames of silence that make sure the end has been heard.
    tail: u64,

    speed: f64,
    /// Changes the speed. Made when first needed, and again after a skip.
    stretcher: Option<Stretcher>,

    /// Where the decoder should go, until it picks that up.
    seek: Option<f64>,
    /// Where the decoder is going, until it gets there.
    seeking: Option<f64>,
    /// The output has yet to drop what it took before a skip.
    flush: bool,

    /// Set once the decoder is done: why it stopped.
    end: Option<Result<(), String>>,
    /// Why the output stopped working.
    output_error: Option<String>,
    paused: bool,
    closed: bool,
    #[cfg(any(target_os = "linux", test))]
    waker: Option<Waker>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            samples: VecDeque::new(),
            first: 0,
            next: 0,
            origin: 0,
            trailing: 0,
            total: 0,
            start: 0.0,
            rate: 0,
            latency: 0,
            tail: 0,
            speed: 1.0,
            stretcher: None,
            seek: None,
            seeking: None,
            flush: false,
            end: None,
            output_error: None,
            paused: false,
            closed: false,
            #[cfg(any(target_os = "linux", test))]
            waker: None,
        }
    }
}

/// What the control thread sees of the pipe.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub closed: bool,
    pub paused: bool,
    pub output_error: Option<String>,
    /// What's being heard, in seconds into the episode.
    pub position: f64,
    /// The output has to drop its audio and call `flushed`.
    pub flush: bool,
    /// Frames the output has taken in all.
    pub total: u64,
    /// There's something for the output to take.
    pub has_data: bool,
    /// Set once the whole episode has been heard: why it ended.
    pub end: Option<Result<(), String>>,
}

/// What the decoder should do after handing over audio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Next {
    Continue,
    /// Go to this time, in seconds, and `begin` there.
    Seek(f64),
    Stop,
}

impl Pipe {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent even if a holder panicked.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Change the state, then wake whoever waits on it.
    fn update<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        self.update_locked(self.lock(), f)
    }

    fn update_locked<R>(
        &self,
        mut state: MutexGuard<'_, State>,
        f: impl FnOnce(&mut State) -> R,
    ) -> R {
        let result = f(&mut state);
        #[cfg(any(target_os = "linux", test))]
        let waker = state.waker.take();
        drop(state);
        self.decoder.notify_all();
        self.control.notify_all();
        #[cfg(any(target_os = "linux", test))]
        if let Some(waker) = waker {
            waker.wake();
        }
        result
    }

    /// The decoder is at `start` seconds, and pushes audio from there on.
    pub fn begin(&self, start: f64, rate: u32) {
        self.update(|state| {
            state.rate = rate;
            if state.seek.is_some() {
                return; // it has to go elsewhere already
            }
            state.seeking = None;
            state.samples.clear();
            state.stretcher = None;
            (state.first, state.next, state.origin) = (0, 0, 0);
            (state.trailing, state.end) = (0, None);
            state.start = start;
        });
    }

    /// Add decoded audio, waiting while the buffer is full.
    pub fn push(&self, samples: &[f32]) -> Next {
        let mut state = self.lock();
        while state.next_step() == Next::Continue && state.is_full() {
            state = self
                .decoder
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.update_locked(state, |state| {
            let next = state.next_step();
            match next {
                Next::Continue => state.samples.extend(samples),
                Next::Seek(_) => state.seek = None,
                Next::Stop => {}
            }
            next
        })
    }

    /// No more audio is coming. Whatever is buffered still plays.
    pub fn finish(&self, end: Result<(), String>) {
        self.update(|state| {
            if state.seek.is_none() {
                state.end = Some(end);
            }
        });
    }

    /// Once finished, wait for a reason to go on: a time to go to, or
    /// `None` when playback is over.
    pub fn wait_for_seek(&self) -> Option<f64> {
        let mut state = self.lock();
        loop {
            match state.next_step() {
                Next::Continue => {
                    state = self
                        .decoder
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Next::Seek(to) => {
                    state.seek = None;
                    return Some(to);
                }
                Next::Stop => return None,
            }
        }
    }

    /// Move by `secs`. Past the end means to the end.
    pub fn skip(&self, secs: f64) {
        self.update(|state| {
            if !state.closed && state.rate > 0 {
                state.skip(secs);
            }
        });
    }

    /// Change how fast it plays; 1 is normal.
    pub fn set_speed(&self, speed: f64) {
        self.update(|state| {
            state.speed = speed;
            if let Some(stretcher) = &mut state.stretcher {
                stretcher.set_speed(speed);
            }
        });
    }

    /// Stop everything attached to the pipe.
    pub fn close(&self) {
        self.update(|state| {
            state.closed = true;
            state.samples = VecDeque::new();
            state.first = state.next;
        });
    }

    /// Describe the output: how far it runs behind what it takes, and how
    /// much silence makes sure that the end has been heard, in frames.
    pub fn set_latency(&self, latency: u64, tail: u64) {
        self.update(|state| (state.latency, state.tail) = (latency, tail));
    }

    /// The output has dropped what it took before a skip.
    pub fn flushed(&self) {
        self.update(|state| state.flush = false);
    }

    pub fn output_lost(&self, message: impl Into<String>) {
        self.update(|state| {
            state.output_error.get_or_insert(message.into());
        });
    }

    /// Flip the pause state, returning the new one, or `None` if playback
    /// is already over.
    pub fn toggle_paused(&self) -> Option<bool> {
        self.update(|state| {
            if state.closed {
                return None;
            }
            state.paused = !state.paused;
            Some(state.paused)
        })
    }

    pub fn status(&self) -> Status {
        let state = self.lock();
        let drained = state.stretcher.as_ref().is_none_or(Stretcher::is_drained);
        let heard = state.ahead() == 0 && drained && state.trailing >= state.latency + state.tail;
        Status {
            closed: state.closed,
            paused: state.paused,
            output_error: state.output_error.clone(),
            position: state.position(),
            flush: state.flush,
            total: state.total,
            has_data: state.ahead() > 0 || state.end.is_some(),
            end: state.end.clone().filter(|_| heard),
        }
    }

    /// Wait until something may have changed, at most `timeout`.
    pub fn wait(&self, timeout: Duration) {
        let state = self.lock();
        if !state.closed {
            let _ = self.control.wait_timeout(state, timeout);
        }
    }

    /// Fill `out` (whole frames) for an output that can't wait: silence
    /// stands in for audio that isn't there.
    #[cfg(any(windows, target_os = "macos", test))]
    pub fn fill(&self, out: &mut [f32]) {
        self.update(|state| {
            let n = if state.flush { 0 } else { state.take(out) };
            out[n..].fill(0.0);
        });
    }

    /// Fill `out` (whole frames) for an output that can wait for audio.
    /// Returns how many samples were written; 0 once the pipe is closed.
    /// After the end of the episode it keeps supplying silence, so that the
    /// output plays everything it has buffered.
    #[cfg(any(target_os = "linux", test))]
    pub fn poll_fill(&self, cx: &mut Context<'_>, out: &mut [f32]) -> Poll<usize> {
        let mut state = self.lock();
        if state.closed {
            return Poll::Ready(0);
        }
        let n = if state.flush { 0 } else { state.take(out) };
        if n == 0 {
            state.waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        drop(state);
        self.decoder.notify_all();
        self.control.notify_all();
        Poll::Ready(n)
    }
}

impl State {
    /// The frame after the last one buffered.
    fn last(&self) -> u64 {
        self.first + (self.samples.len() / CHANNELS) as u64
    }

    /// Frames buffered for the output to take.
    fn ahead(&self) -> u64 {
        self.last() - self.next
    }

    fn is_full(&self) -> bool {
        let secs = BUFFER_SECS as f64 * self.speed.max(1.0);
        self.ahead() as f64 >= f64::from(self.rate) * secs
    }

    fn next_step(&self) -> Next {
        if self.closed {
            Next::Stop
        } else {
            self.seek.map_or(Next::Continue, Next::Seek)
        }
    }

    fn position(&self) -> f64 {
        if let Some(target) = self.seeking {
            return target;
        }
        // What's on its way out, in frames of the episode.
        let latency = self.latency.saturating_sub(self.trailing) as f64;
        let behind = match &self.stretcher {
            Some(stretcher) => stretcher.held() + latency * self.speed,
            None => latency,
        };
        let played = (self.next as f64 - behind).clamp(self.origin as f64, self.next as f64);
        self.start + played / f64::from(self.rate.max(1))
    }

    fn skip(&mut self, secs: f64) {
        let target = (self.position() + secs).max(0.0);
        self.flush = true;
        self.trailing = 0;
        self.stretcher = None;

        if self.seeking.is_none() {
            let frame = ((target - self.start) * f64::from(self.rate)).round();
            let past_end = self.end.is_some() && frame > self.last() as f64;
            if past_end || (self.first as f64..=self.last() as f64).contains(&frame) {
                self.next = (frame as u64).min(self.last());
                self.origin = self.next;
                return;
            }
        }
        self.samples.clear();
        self.first = self.next;
        self.end = None;
        self.seek = Some(target);
        self.seeking = Some(target);
    }

    /// Copy audio into `out`, padding with silence after the end. Returns
    /// how many samples were written.
    fn take(&mut self, out: &mut [f32]) -> usize {
        if self.stretcher.is_none() && self.speed != 1.0 {
            self.stretcher = Stretcher::new(self.rate, self.speed);
        }
        // Once there is one it's kept, as it still holds some audio.
        let n = match self.stretcher.take() {
            Some(mut stretcher) => {
                let n = self.take_stretched(&mut stretcher, out);
                self.stretcher = Some(stretcher);
                n
            }
            None => {
                let n = self.ahead().min((out.len() / CHANNELS) as u64);
                for (dst, src) in out.iter_mut().zip(self.advance(n)) {
                    *dst = src;
                }
                n as usize * CHANNELS
            }
        };
        self.total += (n / CHANNELS) as u64;

        let old = (self.next - self.first).saturating_sub(u64::from(self.rate) * HISTORY_SECS);
        self.samples.drain(..old as usize * CHANNELS);
        self.first += old;

        if self.end.is_none() {
            return n;
        }
        let silence = ((out.len() - n) / CHANNELS) as u64;
        out[n..].fill(0.0);
        self.trailing += silence;
        self.total += silence;
        out.len()
    }

    fn take_stretched(&mut self, stretcher: &mut Stretcher, out: &mut [f32]) -> usize {
        while stretcher.available() < out.len() / CHANNELS {
            let n = self.ahead().min(STRETCH_FRAMES);
            if n > 0 {
                let samples: Vec<f32> = self.advance(n).collect();
                stretcher.write(&samples);
                continue;
            }
            if self.end.is_some() {
                stretcher.finish();
            }
            break;
        }
        stretcher.read(out)
    }

    /// The next `frames` buffered frames, which count as taken.
    fn advance(&mut self, frames: u64) -> impl Iterator<Item = f32> {
        let from = (self.next - self.first) as usize * CHANNELS;
        self.next += frames;
        let to = from + frames as usize * CHANNELS;
        self.samples.range(from..to).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct CountWakes(AtomicUsize);

    impl std::task::Wake for CountWakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A pipe at 10 frames per second, holding `secs` seconds from `start`
    /// on, in which every sample is its own time.
    fn pipe(start: u32, secs: u32) -> Pipe {
        let pipe = Pipe::default();
        pipe.begin(f64::from(start), 10);
        push(&pipe, start, secs);
        pipe
    }

    fn push(pipe: &Pipe, start: u32, secs: u32) {
        for i in start * 10..(start + secs) * 10 {
            assert_eq!(pipe.push(&[i as f32 / 10.0; CHANNELS]), Next::Continue);
        }
    }

    /// Take `secs` of audio, and return the first and last sample.
    fn take(pipe: &Pipe, secs: usize) -> (f32, f32) {
        let mut out = vec![-1.0; secs * 10 * CHANNELS];
        pipe.fill(&mut out);
        (out[0], out[out.len() - 1])
    }

    #[test]
    fn supplies_audio_then_silence() {
        let wakes = Arc::new(CountWakes::default());
        let waker = Waker::from(wakes.clone());
        let mut cx = Context::from_waker(&waker);
        let pipe = pipe(0, 0);
        pipe.set_latency(1, 1);
        let mut out = [9.0; 4];

        // Nothing yet: wait, and get woken by new audio.
        assert_eq!(pipe.poll_fill(&mut cx, &mut out), Poll::Pending);
        pipe.push(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
        assert_eq!(pipe.poll_fill(&mut cx, &mut out), Poll::Ready(4));
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);

        // The end is only reported once it has been heard.
        pipe.finish(Ok(()));
        assert_eq!(pipe.poll_fill(&mut cx, &mut out), Poll::Ready(4));
        assert_eq!(out, [0.5, 0.6, 0.0, 0.0]);
        assert_eq!(pipe.status().end, None);
        assert_eq!(pipe.poll_fill(&mut cx, &mut out), Poll::Ready(4));
        let status = pipe.status();
        assert_eq!((status.total, status.position), (6, 0.3));
        assert_eq!(status.end, Some(Ok(())));

        pipe.close();
        assert_eq!(pipe.poll_fill(&mut cx, &mut out), Poll::Ready(0));
        assert_eq!(pipe.push(&[0.0; 2]), Next::Stop);
        assert_eq!(pipe.wait_for_seek(), None);
        assert_eq!(pipe.toggle_paused(), None);
    }

    #[test]
    fn underrun_is_silent_and_not_counted() {
        let pipe = pipe(5, 1);
        assert_eq!(take(&pipe, 2), (5.0, 0.0));
        assert_eq!(pipe.status().position, 6.0);
    }

    #[test]
    fn close_releases_a_blocked_decoder() {
        let pipe = Arc::new(pipe(0, BUFFER_SECS as u32));
        let pusher = std::thread::spawn({
            let pipe = pipe.clone();
            move || pipe.push(&[0.0; 2])
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!pusher.is_finished());
        pipe.close();
        assert_eq!(pusher.join().unwrap(), Next::Stop);
    }

    #[test]
    fn skips_within_the_buffer() {
        let pipe = pipe(100, 15);
        pipe.set_latency(5, 0);
        take(&pipe, 12);
        assert_eq!(pipe.status().position, 111.5);

        // Back into what has been played. The output gets nothing until it
        // has dropped the audio it took before.
        pipe.skip(-10.0);
        let status = pipe.status();
        assert!(status.flush);
        assert_eq!(status.position, 101.5);
        assert_eq!(take(&pipe, 1), (0.0, 0.0));
        pipe.flushed();
        assert_eq!(take(&pipe, 1).0, 101.5);

        // Ahead, into what has been decoded.
        pipe.skip(10.0);
        pipe.flushed();
        assert_eq!(pipe.status().position, 112.0);
        assert_eq!(take(&pipe, 1).0, 112.0);

        // Past the end of the episode, which is known here.
        pipe.finish(Ok(()));
        pipe.skip(30.0);
        pipe.flushed();
        assert_eq!(pipe.status().position, 115.0);
        take(&pipe, 1);
        assert_eq!(pipe.status().end, Some(Ok(())));
        // And back from there.
        pipe.skip(-10.0);
        pipe.flushed();
        assert_eq!(pipe.status().end, None);
        assert_eq!(take(&pipe, 1).0, 105.0);
    }

    const RATE: u32 = 8000;

    /// A pipe with all `secs` seconds of an episode that's a 200 Hz tone.
    fn tone(secs: u32) -> Pipe {
        let pipe = Pipe::default();
        pipe.begin(0.0, RATE);
        pipe.lock().samples.extend((0..RATE * secs).flat_map(|i| {
            let time = f64::from(i) / f64::from(RATE);
            [(std::f64::consts::TAU * 200.0 * time).sin() as f32 * 0.5; CHANNELS]
        }));
        pipe.finish(Ok(()));
        pipe
    }

    /// Take everything in pieces, with the position after each.
    fn take_all(pipe: &Pipe) -> (Vec<f32>, Vec<f64>) {
        let (mut samples, mut positions) = (Vec::<f32>::new(), Vec::new());
        while pipe.status().end.is_none() {
            let mut out = [0.0; 400 * CHANNELS];
            pipe.fill(&mut out);
            samples.extend(out.iter().step_by(CHANNELS));
            positions.push(pipe.status().position);
        }
        // The last piece may be partly silence.
        let len = samples.iter().rposition(|s| s.abs() > 0.001).unwrap() + 1;
        samples.truncate(len);
        (samples, positions)
    }

    #[test]
    fn changes_speed_but_not_pitch() {
        for speed in [0.5, 0.8, 1.1, 1.5, 2.0, 2.5, 3.0] {
            let pipe = tone(60);
            pipe.set_speed(speed);
            let (samples, positions) = take_all(&pipe);
            let secs = samples.len() as f64 / f64::from(RATE);
            let expected = 60.0 / speed;
            // Sonic rounds pitch periods to whole frames: coarse at this rate.
            assert!((secs / expected - 1.0).abs() < 0.02, "{speed}: {secs}");
            let cycles = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
            let pitch = cycles.count() as f64 / secs;
            assert!((pitch - 200.0).abs() < 3.0, "{speed}: {pitch} Hz");

            // The position keeps up with what's heard all the way.
            for (i, position) in positions.iter().enumerate() {
                let share = ((i + 1) * 400) as f64 / samples.len() as f64;
                let heard = 60.0 * share.min(1.0);
                assert!(
                    (position - heard).abs() < 0.2,
                    "{speed}: {position} at {heard}"
                );
            }
            assert!(positions.is_sorted());
            assert_eq!(positions.last(), Some(&60.0));
        }
    }

    #[test]
    fn speed_can_change_while_playing() {
        let pipe = tone(30);
        pipe.set_latency(800, 80);
        take_audio(&pipe, 10 * RATE);
        assert!((pipe.status().position - 9.9).abs() < 0.001);
        pipe.set_speed(2.0);
        take_audio(&pipe, 5 * RATE);
        assert!((pipe.status().position - 19.8).abs() < 0.1);

        // Skipping goes by the episode's time, not by playing time.
        pipe.skip(-10.0);
        pipe.flushed();
        assert!((pipe.status().position - 9.8).abs() < 0.1);
        take_audio(&pipe, 5 * RATE);
        assert!((pipe.status().position - 19.6).abs() < 0.2);

        // Back at normal speed, nothing goes missing.
        pipe.set_speed(1.0);
        let (samples, positions) = take_all(&pipe);
        let secs = samples.len() as f64 / f64::from(RATE);
        assert!((secs - 10.2).abs() < 0.2, "{secs}");
        assert_eq!(positions.last(), Some(&30.0));
    }

    fn take_audio(pipe: &Pipe, frames: u32) {
        for _ in 0..frames / 400 {
            pipe.fill(&mut [0.0; 400 * CHANNELS]);
        }
    }

    #[test]
    fn keeps_limited_history() {
        let pipe = pipe(0, 15);
        for start in 15..60 {
            take(&pipe, 1);
            push(&pipe, start, 1);
        }
        assert_eq!(pipe.lock().first, 150);
        pipe.skip(-30.0);
        assert!(pipe.lock().seek.is_none());
        assert_eq!(pipe.status().position, 15.0);
        pipe.skip(-1.0);
        assert_eq!(pipe.lock().seek, Some(14.0));
    }

    #[test]
    fn hands_longer_skips_to_the_decoder() {
        let pipe = pipe(100, 15);
        pipe.skip(30.0);
        assert_eq!(pipe.status().position, 130.0);
        // Another before the decoder got to it adds up.
        pipe.skip(30.0);
        assert_eq!(pipe.status().position, 160.0);
        assert_eq!(pipe.push(&[0.0; 2]), Next::Seek(160.0));

        // And another while it's on its way there.
        pipe.skip(-10.0);
        pipe.begin(160.0, 10);
        pipe.finish(Ok(()));
        assert!(!pipe.status().has_data);
        assert_eq!(pipe.status().position, 150.0);
        assert_eq!(pipe.wait_for_seek(), Some(150.0));
        pipe.begin(150.0, 10);
        push(&pipe, 150, 1);
        pipe.flushed();
        assert_eq!(take(&pipe, 1).0, 150.0);

        // Not before the start.
        pipe.skip(-1000.0);
        assert_eq!(pipe.status().position, 0.0);
        assert_eq!(pipe.push(&[0.0; 2]), Next::Seek(0.0));
    }
}
