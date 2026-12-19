//! Audio playback inside this process, with no external player.
//!
//! Each `play` gets its own session of two threads: one downloads and
//! decodes the episode into a `Pipe`, the other owns the audio output that
//! drains it and reports progress. Starting another episode, or dropping
//! the player, closes the pipe, which ends both threads.

mod decode;
mod http;
mod output;
#[cfg(any(windows, target_os = "macos"))]
mod output_cpal;
#[cfg(target_os = "linux")]
mod output_pulse;
mod pipe;
mod resample;
mod stretch;
#[cfg(test)]
mod tests;

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};
use std::time::{Duration, Instant};

use symphonia::core::formats::probe::Hint;
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use super::{AudioBackend, PlayerEvent, Speed};
use decode::{Arrived, Decoder};
use http::HttpSource;
use pipe::{Next, Pipe};

/// How often the control thread looks at the position when nothing wakes it.
const TICK: Duration = Duration::from_millis(100);
/// An output that takes no audio for this long has stopped working.
const STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Extra silence to play at the end, so that stopping the output doesn't cut
/// off what the sound hardware still has buffered.
const TAIL_MS: u64 = 100;
/// Names of our threads start with this.
const THREAD_PREFIX: &str = "audio-";

pub struct NativePlayer {
    http: reqwest::Client,
    runtime: Handle,
    open_output: output::Open,
    required_rate: fn() -> Option<u32>,
    events: UnboundedSender<PlayerEvent>,
    current: Arc<Mutex<Current>>,
}

/// The session allowed to send events.
#[derive(Default)]
struct Current {
    id: u64,
    session: Option<Session>,
    speed: Speed,
}

struct Session {
    pipe: Arc<Pipe>,
    cancel: watch::Sender<bool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.pipe.close();
        let _ = self.cancel.send(true);
    }
}

impl NativePlayer {
    /// Must be called within a tokio runtime, which does the downloading.
    pub fn start(events: UnboundedSender<PlayerEvent>) -> anyhow::Result<Self> {
        output::check()?;
        keep_panics_quiet();
        Self::with_output(events, output::open, output::required_rate)
    }

    fn with_output(
        events: UnboundedSender<PlayerEvent>,
        open_output: output::Open,
        required_rate: fn() -> Option<u32>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            http: http::client()?,
            runtime: Handle::try_current()?,
            open_output,
            required_rate,
            events,
            current: Arc::default(),
        })
    }
}

impl AudioBackend for NativePlayer {
    fn play(&self, url: &str, start_at: u64) {
        let pipe = Arc::new(Pipe::default());
        let (cancel, cancelled) = watch::channel(false);
        let id = {
            let mut current = lock(&self.current);
            current.id += 1;
            pipe.set_speed(current.speed.factor());
            current.session = Some(Session {
                pipe: pipe.clone(),
                cancel,
            });
            current.id
        };
        let worker = Worker {
            events: Events {
                id,
                current: self.current.clone(),
                sender: self.events.clone(),
            },
            pipe,
            open_output: self.open_output,
            required_rate: self.required_rate,
        };
        worker.events.send(PlayerEvent::Paused(false));

        let (http, runtime, url) = (self.http.clone(), self.runtime.clone(), url.to_string());
        let events = worker.events.clone();
        spawn(
            "decode",
            &events,
            move |worker| {
                let open = |at: f64, rate: Option<u32>| {
                    let (http, runtime) = (http.clone(), runtime.clone());
                    let source = HttpSource::open(http, runtime, cancelled.clone(), &url)?;
                    open_decoder(source, at, rate)
                };
                worker.decode(open, start_at as f64)
            },
            worker,
        );
    }

    fn skip(&self, secs: i64) {
        if let Some(session) = &lock(&self.current).session {
            session.pipe.skip(secs as f64);
        }
    }

    fn set_speed(&self, speed: Speed) {
        let mut current = lock(&self.current);
        current.speed = speed;
        if let Some(session) = &current.session {
            session.pipe.set_speed(speed.factor());
        }
    }

    fn toggle_pause(&self) {
        let current = lock(&self.current);
        if let Some(session) = &current.session
            && let Some(paused) = session.pipe.toggle_paused()
        {
            // Sent with the lock held, so it can't follow the session's end.
            let _ = self.events.send(PlayerEvent::Paused(paused));
        }
    }
}

impl Drop for NativePlayer {
    fn drop(&mut self) {
        let mut current = lock(&self.current);
        current.id += 1; // silences the old session
        current.session = None;
    }
}

fn lock(current: &Mutex<Current>) -> MutexGuard<'_, Current> {
    current.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends a session's events, until another session replaces it.
#[derive(Clone)]
struct Events {
    id: u64,
    current: Arc<Mutex<Current>>,
    sender: UnboundedSender<PlayerEvent>,
}

impl Events {
    fn send(&self, event: PlayerEvent) {
        let current = lock(&self.current);
        if current.id == self.id {
            let _ = self.sender.send(event);
        }
    }

    /// Send the event that ends the session, and stop it.
    fn end(&self, event: PlayerEvent) {
        let mut current = lock(&self.current);
        if current.id == self.id && current.session.take().is_some() {
            let _ = self.sender.send(event);
        }
    }
}

/// A panic on one of our threads only ends the episode, so keep it from
/// reaching the terminal UI's panic hook, which gives up the terminal.
fn keep_panics_quiet() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let ours = std::thread::current()
                .name()
                .is_some_and(|name| name.starts_with(THREAD_PREFIX));
            if !ours {
                hook(info);
            }
        }));
    });
}

/// Run a session's thread. An error (or panic) ends the session.
fn spawn(
    name: &str,
    events: &Events,
    run: impl FnOnce(&Worker) -> anyhow::Result<()> + Send + 'static,
    worker: Worker,
) {
    let thread = std::thread::Builder::new()
        .name(format!("{THREAD_PREFIX}{name}"))
        .spawn(move || {
            // The decoder handles untrusted files, so don't rely on it not
            // panicking.
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| run(&worker)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the audio decoder crashed")));
            if let Err(err) = result {
                worker.events.end(PlayerEvent::Failed(format!("{err:#}")));
            }
        });
    if let Err(err) = thread {
        events.end(PlayerEvent::Failed(format!(
            "couldn't start a thread: {err}"
        )));
    }
}

/// Open a file at `at` seconds, or return `None` if that's past the end.
fn open_decoder(source: HttpSource, at: f64, rate: Option<u32>) -> anyhow::Result<Option<Decoder>> {
    let mut hint = Hint::new();
    if let Some(mime) = source.content_type() {
        hint.mime_type(mime);
    }
    if let Some(extension) = source.extension() {
        hint.with_extension(extension);
    }
    Decoder::open(Box::new(source), &hint, at, rate)
}

/// What a session's threads share.
#[derive(Clone)]
struct Worker {
    events: Events,
    pipe: Arc<Pipe>,
    open_output: output::Open,
    required_rate: fn() -> Option<u32>,
}

impl Worker {
    /// Decode the episode into the pipe, starting the output once it's
    /// clear that it can be played. `open` opens it at a time and, if
    /// given, a sample rate.
    fn decode(
        &self,
        open: impl Fn(f64, Option<u32>) -> anyhow::Result<Option<Decoder>>,
        start_at: f64,
    ) -> anyhow::Result<()> {
        let Some(mut decoder) = open(start_at, (self.required_rate)())? else {
            self.events.send(PlayerEvent::FileLoaded);
            self.events.end(PlayerEvent::Finished);
            return Ok(());
        };

        let rate = decoder.rate();
        self.pipe.begin(decoder.start(), rate);
        self.events.send(PlayerEvent::FileLoaded);
        if let Some(duration) = decoder.duration() {
            self.events.send(PlayerEvent::Duration(duration as u64));
        }
        spawn(
            "output",
            &self.events,
            move |worker| worker.output(rate),
            self.clone(),
        );

        // Returns whether there's audio from there on.
        let go_to = |decoder: &mut Decoder, to| -> anyhow::Result<bool> {
            match decoder.go_to(to)? {
                Arrived::There => {}
                Arrived::AtEnd => return Ok(false),
                Arrived::CannotGoBack => match open(to, Some(rate))? {
                    Some(reopened) => *decoder = reopened,
                    None => return Ok(false),
                },
            }
            self.pipe.begin(decoder.start(), rate);
            Ok(true)
        };
        let mut samples = Vec::new();
        let mut seek = None;
        loop {
            let more = match seek.take() {
                Some(to) => go_to(&mut decoder, to),
                None => Ok(true),
            };
            let next = match more.and_then(|more| Ok(more && decoder.next(&mut samples)?)) {
                Ok(true) => self.pipe.push(&samples),
                // The end, or an error, is reported once the audio before
                // it has played. Until then it's possible to skip back.
                end => {
                    self.pipe
                        .finish(end.map(drop).map_err(|err| format!("{err:#}")));
                    self.pipe.wait_for_seek().map_or(Next::Stop, Next::Seek)
                }
            };
            match next {
                Next::Continue => {}
                Next::Seek(to) => seek = Some(to),
                Next::Stop => return Ok(()),
            }
        }
    }

    /// Play the pipe and report progress until it ends or is closed.
    fn output(&self, rate: u32) -> anyhow::Result<()> {
        let mut paused = self.pipe.status().paused;
        let mut output = (self.open_output)(rate, paused, self.pipe.clone())?;
        self.pipe
            .set_latency(output.latency_frames(), u64::from(rate) * TAIL_MS / 1000);

        let mut last_position = None;
        let mut last_total = 0;
        let mut last_progress = Instant::now();
        loop {
            let status = self.pipe.status();
            if status.closed {
                return Ok(());
            }
            let mut lost = status.output_error;
            if lost.is_none() && status.paused != paused {
                paused = status.paused;
                last_progress = Instant::now();
                lost = output.set_paused(paused).err().map(|e| format!("{e:#}"));
            }
            if lost.is_none() && status.flush {
                lost = output.flush().err().map(|e| format!("{e:#}"));
                self.pipe.flushed();
            }

            if status.total != last_total || paused || !status.has_data {
                last_total = status.total;
                last_progress = Instant::now();
            } else if last_progress.elapsed() > STALL_TIMEOUT {
                lost = lost.or(Some("the audio output stopped".into()));
            }
            if let Some(message) = lost {
                self.events
                    .end(PlayerEvent::Exited(format!("native audio: {message}")));
                return Ok(());
            }

            let position = status.position as u64;
            if last_position != Some(position) {
                last_position = Some(position);
                self.events.send(PlayerEvent::Position(position));
            }
            if let Some(end) = status.end {
                self.events.end(match end {
                    Ok(()) => PlayerEvent::Finished,
                    Err(message) => PlayerEvent::Failed(message),
                });
                return Ok(());
            }
            self.pipe.wait(TICK);
        }
    }
}
