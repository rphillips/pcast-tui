//! Plays generated files from a local HTTP server, through an output that
//! makes no sound and runs faster than real time.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::output::Output;
use super::pipe::CHANNELS;
use super::*;

const RATE: u32 = 8000;
/// How much faster than real time the test output plays.
const SPEED: u32 = 10;

struct SilentOutput {
    paused: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

fn open_silent(rate: u32, paused: bool, pipe: Arc<Pipe>) -> anyhow::Result<Box<dyn Output>> {
    let output = SilentOutput {
        paused: Arc::new(AtomicBool::new(paused)),
        stopped: Arc::default(),
    };
    let (paused, stopped) = (output.paused.clone(), output.stopped.clone());
    std::thread::spawn(move || {
        // 10 ms of audio at a time.
        let mut buf = vec![0.0; rate as usize / 100 * CHANNELS];
        while !stopped.load(Ordering::Relaxed) {
            if !paused.load(Ordering::Relaxed) {
                pipe.fill(&mut buf);
            }
            std::thread::sleep(Duration::from_millis(10) / SPEED);
        }
    });
    Ok(Box::new(output))
}

impl Output for SilentOutput {
    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        self.paused.store(paused, Ordering::Relaxed);
        Ok(())
    }

    fn latency_frames(&self) -> u64 {
        80
    }
}

impl Drop for SilentOutput {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

/// The value of a test file's nth frame: a ramp, so that misplaced audio
/// shows.
fn sample(frame: usize) -> i16 {
    (frame % 30000) as i16
}

/// A mono 16-bit WAV file `secs` long.
fn wav(secs: u32) -> Vec<u8> {
    let frames = RATE * secs;
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + frames * 2).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes()); // PCM
    wav.extend(1u16.to_le_bytes()); // mono
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((frames * 2).to_le_bytes());
    wav.extend((0..frames as usize).flat_map(|i| sample(i).to_le_bytes()));
    wav
}

#[derive(Clone, Copy)]
struct Behavior {
    /// Honor range requests.
    ranges: bool,
    /// Close each connection after this much of the body.
    cut_after: usize,
}

const GOOD: Behavior = Behavior {
    ranges: true,
    cut_after: usize::MAX,
};

struct Server {
    url: String,
    requests: Arc<AtomicUsize>,
}

/// Serves `file` at /audio.wav, and redirects /episode.wav there.
async fn serve(file: Vec<u8>, behavior: Behavior) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let file = Arc::new(file);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::Relaxed);
            let file = file.clone();
            tokio::spawn(async move {
                let _ = respond(stream, &file, behavior).await;
            });
        }
    });
    Server { url, requests }
}

async fn respond(mut stream: TcpStream, file: &[u8], behavior: Behavior) -> std::io::Result<()> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await?);
    }
    let request = String::from_utf8_lossy(&request).to_lowercase();
    let path = request.split(' ').nth(1).unwrap_or_default();
    if path == "/episode.wav" {
        let reply = "HTTP/1.1 302 Found\r\nLocation: /audio.wav\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n";
        return stream.write_all(reply.as_bytes()).await;
    }
    if path != "/audio.wav" {
        let reply = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        return stream.write_all(reply.as_bytes()).await;
    }
    let start: usize = request
        .split("range: bytes=")
        .nth(1)
        .filter(|_| behavior.ranges)
        .and_then(|r| r.split('-').next()?.parse().ok())
        .unwrap_or(0);
    let body = &file[start..];
    let status = if behavior.ranges {
        format!(
            "206 Partial Content\r\nContent-Range: bytes {start}-{}/{}",
            file.len() - 1,
            file.len()
        )
    } else {
        "200 OK".into()
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream
        .write_all(&body[..body.len().min(behavior.cut_after)])
        .await
}

fn player() -> (NativePlayer, UnboundedReceiver<PlayerEvent>) {
    player_at(|| None)
}

/// A player whose output needs a certain sample rate.
fn player_at(rate: fn() -> Option<u32>) -> (NativePlayer, UnboundedReceiver<PlayerEvent>) {
    let (tx, rx) = unbounded_channel();
    (
        NativePlayer::with_output(tx, open_silent, rate).unwrap(),
        rx,
    )
}

async fn next(rx: &mut UnboundedReceiver<PlayerEvent>) -> PlayerEvent {
    tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the player went away")
}

/// Events up to and including the one that ends playback.
async fn until_end(rx: &mut UnboundedReceiver<PlayerEvent>) -> Vec<PlayerEvent> {
    let mut seen = Vec::new();
    loop {
        seen.push(next(rx).await);
        if let Some(PlayerEvent::Finished | PlayerEvent::Failed(_) | PlayerEvent::Exited(_)) =
            seen.last()
        {
            return seen;
        }
    }
}

/// Check the events of an episode played from `start` to its end. A busy
/// machine may pass over some seconds, as the test output plays so fast.
fn assert_played(events: &[PlayerEvent], duration: u64, start: u64) {
    let [
        PlayerEvent::Paused(false),
        PlayerEvent::FileLoaded,
        PlayerEvent::Duration(d),
        positions @ ..,
        PlayerEvent::Finished,
    ] = events
    else {
        panic!("{events:?}");
    };
    assert_eq!(*d, duration);
    let positions: Vec<u64> = positions
        .iter()
        .map(|event| match event {
            PlayerEvent::Position(secs) => *secs,
            _ => panic!("{events:?}"),
        })
        .collect();
    assert!(positions.is_sorted_by(|a, b| a < b), "{positions:?}");
    assert!((start..=start + 1).contains(&positions[0]), "{positions:?}");
    assert_eq!(positions.last(), Some(&duration));
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_to_the_end() {
    let server = serve(wav(4), GOOD).await;
    let (player, mut rx) = player();
    player.play(&format!("{}/episode.wav", server.url), 0);
    assert_played(&until_end(&mut rx).await, 4, 0);
    // The redirect and the file.
    assert_eq!(server.requests.load(Ordering::Relaxed), 2);
}

/// As on macOS, where audio is converted to the device's rate.
#[tokio::test(flavor = "multi_thread")]
async fn plays_to_the_end_at_another_rate() {
    let server = serve(wav(4), GOOD).await;
    for rate in [|| Some(44100), || Some(48000)] {
        let (player, mut rx) = player_at(rate);
        player.play(&format!("{}/audio.wav", server.url), 2);
        assert_played(&until_end(&mut rx).await, 4, 2);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resumes_partway() {
    for ranges in [true, false] {
        let server = serve(wav(60), Behavior { ranges, ..GOOD }).await;
        let (player, mut rx) = player();
        player.play(&format!("{}/audio.wav", server.url), 57);
        assert_played(&until_end(&mut rx).await, 60, 57);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resuming_past_the_end_finishes() {
    let server = serve(wav(2), GOOD).await;
    let (player, mut rx) = player();
    player.play(&format!("{}/audio.wav", server.url), 5);
    assert_eq!(
        until_end(&mut rx).await.last(),
        Some(&PlayerEvent::Finished)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pauses() {
    let server = serve(wav(5), GOOD).await;
    let (player, mut rx) = player();
    player.play(&format!("{}/audio.wav", server.url), 0);
    reach(&mut rx, 1).await;

    player.toggle_pause();
    while next(&mut rx).await != PlayerEvent::Paused(true) {}
    tokio::time::sleep(Duration::from_millis(50)).await;
    while rx.try_recv().is_ok() {} // what was already on its way
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(rx.try_recv().is_err(), "kept playing while paused");

    player.toggle_pause();
    assert_eq!(next(&mut rx).await, PlayerEvent::Paused(false));
    assert_eq!(
        until_end(&mut rx).await.last(),
        Some(&PlayerEvent::Finished)
    );
    // Nothing left to pause.
    player.toggle_pause();
    assert!(rx.try_recv().is_err());
}

/// The next position, passing over anything else but the end.
async fn next_position(rx: &mut UnboundedReceiver<PlayerEvent>) -> u64 {
    loop {
        match next(rx).await {
            PlayerEvent::Position(secs) => return secs,
            PlayerEvent::Finished | PlayerEvent::Failed(_) | PlayerEvent::Exited(_) => {
                panic!("ended early")
            }
            _ => {}
        }
    }
}

/// Wait until playback has got to `secs`.
async fn reach(rx: &mut UnboundedReceiver<PlayerEvent>, secs: u64) {
    while next_position(rx).await < secs {}
}

#[tokio::test(flavor = "multi_thread")]
async fn skips() {
    for ranges in [true, false] {
        let server = serve(wav(300), Behavior { ranges, ..GOOD }).await;
        let (player, mut rx) = player();
        player.play(&format!("{}/audio.wav", server.url), 100);
        reach(&mut rx, 102).await;
        player.toggle_pause();
        while next(&mut rx).await != PlayerEvent::Paused(true) {}
        tokio::time::sleep(Duration::from_millis(50)).await;
        while rx.try_recv().is_ok() {}

        // While paused, each skip shows where it will play from. These go
        // beyond the buffer in both directions.
        let mut at = None;
        for secs in [30, 30, 30, -10, -100, -10] {
            player.skip(secs);
            let position = next_position(&mut rx).await;
            if let Some(at) = at {
                // Either side of a whole second.
                let expected: u64 = at;
                assert!(position.abs_diff(expected.saturating_add_signed(secs)) <= 1);
            }
            at = Some(position);
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(rx.try_recv().is_err(), "moved while paused");
        }
        let at = at.unwrap();

        player.toggle_pause();
        assert_eq!(next(&mut rx).await, PlayerEvent::Paused(false));
        let position = next_position(&mut rx).await;
        assert!(
            (at + 1..at + 10).contains(&position),
            "{position} after {at}"
        );

        // Past the end finishes.
        for _ in 0..12 {
            player.skip(30);
        }
        assert_eq!(
            until_end(&mut rx).await.last(),
            Some(&PlayerEvent::Finished)
        );
        player.skip(-10); // nothing left to skip in
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failure_leaves_the_player_usable() {
    let server = serve(wav(1), GOOD).await;
    let (player, mut rx) = player();
    player.play(&format!("{}/missing.wav", server.url), 0);
    let failed = until_end(&mut rx).await;
    assert!(
        matches!(failed.last(), Some(PlayerEvent::Failed(m)) if m.contains("404")),
        "{failed:?}"
    );
    player.play(&format!("{}/audio.wav", server.url), 0);
    assert_played(&until_end(&mut rx).await, 1, 0);

    let server = serve(b"<html>Not audio</html>".repeat(1000), GOOD).await;
    player.play(&format!("{}/audio.wav", server.url), 0);
    let failed = until_end(&mut rx).await;
    assert!(
        matches!(failed.last(), Some(PlayerEvent::Failed(m)) if m.contains("--audio mpv")),
        "{failed:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_episode_silences_the_old_one() {
    let (long, short) = (serve(wav(60), GOOD).await, serve(wav(2), GOOD).await);
    let (player, mut rx) = player();
    player.play(&format!("{}/audio.wav", long.url), 30);
    reach(&mut rx, 31).await;

    player.play(&format!("{}/audio.wav", short.url), 0);
    while next(&mut rx).await != PlayerEvent::Paused(false) {}
    let mut events = vec![PlayerEvent::Paused(false)];
    events.extend(until_end(&mut rx).await);
    assert_played(&events, 2, 0);

    // Dropping the player stops it without a word.
    player.play(&format!("{}/audio.wav", long.url), 0);
    reach(&mut rx, 1).await;
    drop(player);
    while let Some(event) = rx.recv().await {
        assert!(matches!(event, PlayerEvent::Position(_)), "{event:?}");
    }
}

/// Every sample arrives, once and in order, whatever the connection does.
#[tokio::test(flavor = "multi_thread")]
async fn survives_dropped_connections() {
    let secs = 20;
    let file = wav(secs);
    let cut_after = file.len() / 3;
    for (ranges, start_at) in [(true, 0.0), (true, 11.0), (false, 0.0)] {
        // Without ranges each connection starts over, so let one complete.
        let cut_after = if ranges { cut_after } else { usize::MAX };
        let server = serve(file.clone(), Behavior { ranges, cut_after }).await;
        let url = format!("{}/episode.wav", server.url);
        let runtime = Handle::current();
        let samples = tokio::task::spawn_blocking(move || {
            let (_keep, cancel) = watch::channel(false);
            let source = HttpSource::open(http::client().unwrap(), runtime, cancel, &url).unwrap();
            let mut decoder = Decoder::open(Box::new(source), &Hint::new(), start_at, None)
                .unwrap()
                .unwrap();
            let first = (decoder.start() * f64::from(RATE)).round() as usize;
            let (mut all, mut piece) = (Vec::new(), Vec::new());
            while decoder.next(&mut piece).unwrap() {
                all.extend_from_slice(&piece);
            }
            (first, all)
        });
        let (first, samples) = samples.await.unwrap();
        assert_eq!(first, (start_at * f64::from(RATE)) as usize);
        assert_eq!(samples.len() / CHANNELS, (RATE * secs) as usize - first);
        for (i, frame) in samples.as_chunks::<CHANNELS>().0.iter().enumerate() {
            let expected = f32::from(sample(first + i)) / 32768.0;
            assert_eq!(*frame, [expected, expected], "frame {}", first + i);
        }
        if ranges && start_at == 0.0 {
            assert!(server.requests.load(Ordering::Relaxed) >= 4);
        }
    }
}

/// Plays silence through the real audio system. Run with
/// `cargo test -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
async fn plays_at_the_chosen_speed() {
    let server = serve(wav(60), GOOD).await;
    let url = format!("{}/audio.wav", server.url);
    let (player, mut rx) = player();
    // Kept from before the first episode, and for the next.
    player.set_speed(Speed::new(3.0).unwrap());
    for _ in 0..2 {
        player.play(&url, 0);
        reach(&mut rx, 3).await;
        player.skip(30);
        assert!((32..=35).contains(&next_position(&mut rx).await));
        player.skip(-10);
        assert!((22..=26).contains(&next_position(&mut rx).await));
        assert_eq!(
            until_end(&mut rx).await.last(),
            Some(&PlayerEvent::Finished)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an audio output"]
async fn plays_through_the_audio_system() {
    let mut file = wav(3);
    file[44..].fill(0);
    let server = serve(file, GOOD).await;
    let (tx, mut rx) = unbounded_channel();
    let player = NativePlayer::start(tx).unwrap();
    let started = Instant::now();
    player.play(&format!("{}/audio.wav", server.url), 1);
    assert_played(&until_end(&mut rx).await, 3, 1);
    let took = started.elapsed().as_secs_f64();
    assert!((1.9..4.0).contains(&took), "took {took}s for 2s of audio");

    player.set_speed(Speed::new(2.0).unwrap());
    let started = Instant::now();
    player.play(&format!("{}/audio.wav", server.url), 0);
    assert_played(&until_end(&mut rx).await, 3, 0);
    let took = started.elapsed().as_secs_f64();
    assert!((1.4..2.8).contains(&took), "took {took}s for 3s at 2x");
    player.set_speed(Speed::NORMAL);

    player.play(&format!("{}/audio.wav", server.url), 0);
    reach(&mut rx, 1).await;
    player.toggle_pause();
    while next(&mut rx).await != PlayerEvent::Paused(true) {}
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(rx.try_recv().is_err(), "kept playing while paused");
    player.toggle_pause();
    assert_eq!(
        until_end(&mut rx).await.last(),
        Some(&PlayerEvent::Finished)
    );

    // Skipping drops what the audio system has buffered, so that it's
    // heard at once.
    let mut file = wav(120);
    file[44..].fill(0);
    let server = serve(file, GOOD).await;
    player.play(&format!("{}/audio.wav", server.url), 0);
    while next(&mut rx).await != PlayerEvent::Position(2) {}
    for (secs, expected) in [(30, 32), (-10, 23), (30, 54), (30, 85)] {
        let skipped = Instant::now();
        player.skip(secs);
        assert!(next_position(&mut rx).await.abs_diff(expected) <= 1);
        next_position(&mut rx).await;
        assert!(skipped.elapsed() < Duration::from_millis(2000));
    }
    player.toggle_pause();
    while next(&mut rx).await != PlayerEvent::Paused(true) {}
    player.skip(-10);
    next_position(&mut rx).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(rx.try_recv().is_err(), "kept playing while paused");
    player.toggle_pause();
    next_position(&mut rx).await;
    player.skip(30);
    player.skip(30);
    assert_eq!(
        until_end(&mut rx).await.last(),
        Some(&PlayerEvent::Finished)
    );
}
