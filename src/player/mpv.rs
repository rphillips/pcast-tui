//! Audio playback through an mpv child process, controlled over mpv's JSON
//! IPC socket (<https://mpv.io/manual/stable/#json-ipc>): a Unix socket on
//! Unix, a named pipe on Windows.
//!
//! `MpvPlayer::start` launches mpv and returns at once; commands queue on a
//! channel until the socket is connected. Playback state comes back as
//! `PlayerEvent`s.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::{AudioBackend, PlayerEvent, Speed};

/// How long to wait for mpv to create its IPC socket.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const OBSERVE_PAUSE: u64 = 1;
const OBSERVE_TIME_POS: u64 = 2;
const OBSERVE_DURATION: u64 = 3;

pub struct MpvPlayer {
    commands: UnboundedSender<Value>,
    _child: Child,
    socket: PathBuf,
}

impl MpvPlayer {
    /// Launch mpv. Fails right away if mpv can't be started (e.g. not
    /// installed); later problems arrive as `PlayerEvent::Exited`.
    pub fn start(events: UnboundedSender<PlayerEvent>) -> anyhow::Result<Self> {
        Self::start_with_args(events, &[])
    }

    fn start_with_args(
        events: UnboundedSender<PlayerEvent>,
        extra_args: &[&str],
    ) -> anyhow::Result<Self> {
        let socket = socket_path();
        #[cfg(unix)]
        let _ = std::fs::remove_file(&socket);

        let child = Command::new("mpv")
            .args([
                "--idle=yes",
                "--no-video",
                "--no-terminal",
                "--force-window=no",
                "--audio-display=no",
            ])
            .arg(format!("--input-ipc-server={}", socket.display()))
            .args(extra_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("couldn't start mpv; is it installed and on PATH?")?;

        let (tx, rx) = unbounded_channel();
        tokio::spawn(run_connection(socket.clone(), rx, events));

        Ok(Self {
            commands: tx,
            _child: child,
            socket,
        })
    }

    fn send(&self, cmd: Value) {
        // If the connection task has ended, an Exited event was already sent.
        let _ = self.commands.send(cmd);
    }
}

impl AudioBackend for MpvPlayer {
    fn play(&self, url: &str, start_at: u64) {
        let mut cmd = json!({ "command": ["loadfile", url, "replace"] });
        if start_at > 0 {
            // Named arguments avoid the positional `index` parameter that
            // newer mpv versions inserted before `options`.
            cmd = json!({
                "command": {
                    "name": "loadfile",
                    "url": url,
                    "flags": "replace",
                    "options": format!("start={start_at}"),
                }
            });
        }
        self.send(cmd);
        self.send(json!({ "command": ["set_property", "pause", false] }));
    }

    fn toggle_pause(&self) {
        self.send(json!({ "command": ["cycle", "pause"] }));
    }

    fn skip(&self, secs: i64) {
        self.send(json!({ "command": ["seek", secs, "relative+exact"] }));
    }

    fn set_speed(&self, speed: Speed) {
        // mpv keeps the pitch unless told otherwise, and keeps the speed for
        // the next files.
        self.send(json!({ "command": ["set_property", "speed", speed.factor()] }));
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        // The child is killed by `kill_on_drop`; tidy up the socket file.
        // (A Windows named pipe goes away with mpv.)
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
        #[cfg(windows)]
        let _ = &self.socket;
    }
}

#[cfg(unix)]
fn socket_path() -> PathBuf {
    let dir = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
    dir.join(format!(
        "{}-mpv-{}.sock",
        env!("CARGO_PKG_NAME"),
        std::process::id()
    ))
}

#[cfg(windows)]
fn socket_path() -> PathBuf {
    PathBuf::from(format!(
        r"\\.\pipe\{}-mpv-{}",
        env!("CARGO_PKG_NAME"),
        std::process::id()
    ))
}

#[cfg(unix)]
type IpcStream = tokio::net::UnixStream;

#[cfg(windows)]
type IpcStream = tokio::net::windows::named_pipe::NamedPipeClient;

#[cfg(unix)]
async fn open(socket: &PathBuf) -> std::io::Result<IpcStream> {
    tokio::net::UnixStream::connect(socket).await
}

#[cfg(windows)]
async fn open(socket: &PathBuf) -> std::io::Result<IpcStream> {
    tokio::net::windows::named_pipe::ClientOptions::new().open(socket)
}

async fn connect(socket: &PathBuf) -> anyhow::Result<IpcStream> {
    let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
    loop {
        match open(socket).await {
            Ok(stream) => return Ok(stream),
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(err).context("couldn't connect to mpv"),
        }
    }
}

/// Own the IPC socket: forward queued commands to mpv and translate mpv's
/// messages into `PlayerEvent`s.
async fn run_connection(
    socket: PathBuf,
    mut commands: UnboundedReceiver<Value>,
    events: UnboundedSender<PlayerEvent>,
) {
    let stream = match connect(&socket).await {
        Ok(stream) => stream,
        Err(err) => {
            let _ = events.send(PlayerEvent::Exited(format!("{err:#}")));
            return;
        }
    };
    let (read, mut write) = tokio::io::split(stream);

    let observe = [
        (OBSERVE_PAUSE, "pause"),
        (OBSERVE_TIME_POS, "time-pos"),
        (OBSERVE_DURATION, "duration"),
    ]
    .map(|(id, name)| json!({ "command": ["observe_property", id, name] }));

    let writer = async {
        for cmd in observe.iter() {
            write_line(&mut write, cmd).await?;
        }
        while let Some(cmd) = commands.recv().await {
            write_line(&mut write, &cmd).await?;
        }
        anyhow::Ok(())
    };

    let reader = async {
        let mut lines = BufReader::new(read).lines();
        let mut parser = EventParser::default();
        while let Some(line) = lines.next_line().await? {
            if let Some(event) = parser.parse(&line)
                && events.send(event).is_err()
            {
                break; // the app is gone
            }
        }
        anyhow::Ok(())
    };

    // Whichever side stops first ends the connection: the reader at EOF when
    // mpv exits, the writer when the MpvPlayer is dropped.
    let reason = tokio::select! {
        r = reader => r.err().map_or_else(|| "mpv exited".to_string(), |e| format!("{e:#}")),
        r = writer => r.err().map_or_else(|| "player closed".to_string(), |e| format!("{e:#}")),
    };
    let _ = events.send(PlayerEvent::Exited(reason));
}

async fn write_line(write: &mut (impl AsyncWrite + Unpin), cmd: &Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(cmd)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    Ok(())
}

/// Turns mpv IPC lines into events, dropping sub-second position updates so
/// the UI redraws at most once a second while playing.
#[derive(Default)]
struct EventParser {
    last_position: Option<u64>,
}

impl EventParser {
    fn parse(&mut self, line: &str) -> Option<PlayerEvent> {
        let msg: Value = serde_json::from_str(line).ok()?;
        match msg.get("event")?.as_str()? {
            "property-change" => {
                let data = msg.get("data");
                match msg.get("id")?.as_u64()? {
                    OBSERVE_PAUSE => Some(PlayerEvent::Paused(data?.as_bool()?)),
                    OBSERVE_TIME_POS => {
                        let secs = data?.as_f64()?.max(0.0) as u64;
                        if self.last_position == Some(secs) {
                            return None;
                        }
                        self.last_position = Some(secs);
                        Some(PlayerEvent::Position(secs))
                    }
                    OBSERVE_DURATION => {
                        Some(PlayerEvent::Duration(data?.as_f64()?.max(0.0) as u64))
                    }
                    _ => None,
                }
            }
            "file-loaded" => {
                self.last_position = None;
                Some(PlayerEvent::FileLoaded)
            }
            "end-file" => match msg.get("reason").and_then(Value::as_str) {
                Some("eof") => Some(PlayerEvent::Finished),
                Some("error") => {
                    let detail = msg
                        .get("file_error")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error");
                    Some(PlayerEvent::Failed(detail.to_string()))
                }
                // "stop" (replaced by another file), "quit", "redirect".
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mpv_events() {
        let mut p = EventParser::default();
        let ev = |p: &mut EventParser, s: &str| p.parse(s);

        assert_eq!(
            ev(
                &mut p,
                r#"{"event":"property-change","id":1,"name":"pause","data":true}"#
            ),
            Some(PlayerEvent::Paused(true))
        );
        assert_eq!(
            ev(
                &mut p,
                r#"{"event":"property-change","id":2,"name":"time-pos","data":12.2}"#
            ),
            Some(PlayerEvent::Position(12))
        );
        // Same whole second: suppressed.
        assert_eq!(
            ev(
                &mut p,
                r#"{"event":"property-change","id":2,"name":"time-pos","data":12.9}"#
            ),
            None
        );
        assert_eq!(
            ev(
                &mut p,
                r#"{"event":"property-change","id":3,"name":"duration","data":3141.5}"#
            ),
            Some(PlayerEvent::Duration(3141))
        );
        // Unset properties (no file loaded) have no data.
        assert_eq!(
            ev(
                &mut p,
                r#"{"event":"property-change","id":2,"name":"time-pos"}"#
            ),
            None
        );
        assert_eq!(
            ev(&mut p, r#"{"event":"file-loaded"}"#),
            Some(PlayerEvent::FileLoaded)
        );
        assert_eq!(
            ev(&mut p, r#"{"event":"end-file","reason":"eof"}"#),
            Some(PlayerEvent::Finished)
        );
        assert_eq!(ev(&mut p, r#"{"event":"end-file","reason":"stop"}"#), None);
        assert_eq!(
            ev(
                &mut p,
                r#"{"event":"end-file","reason":"error","file_error":"loading failed"}"#
            ),
            Some(PlayerEvent::Failed("loading failed".into()))
        );
        // Command replies and junk are ignored.
        assert_eq!(ev(&mut p, r#"{"request_id":0,"error":"success"}"#), None);
        assert_eq!(ev(&mut p, "not json"), None);
    }

    /// Write `secs` seconds of silence as a WAV file.
    fn silent_wav(secs: u32) -> PathBuf {
        let rate = 8000u32;
        let data_len = rate * secs * 2;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + data_len).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // PCM
        wav.extend(1u16.to_le_bytes()); // mono
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 2).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(data_len.to_le_bytes());
        wav.resize(wav.len() + data_len as usize, 0);
        let path = std::env::temp_dir().join(format!(
            "{}-test-{}.wav",
            env!("CARGO_PKG_NAME"),
            std::process::id()
        ));
        std::fs::write(&path, wav).unwrap();
        path
    }

    /// Plays a file through a real mpv. Run with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "needs mpv on PATH"]
    async fn plays_through_mpv() {
        let wav = silent_wav(3);
        let (tx, mut rx) = unbounded_channel();
        let player: Box<dyn AudioBackend> =
            Box::new(MpvPlayer::start_with_args(tx, &["--ao=null"]).unwrap());
        player.play(wav.to_str().unwrap(), 1);

        let mut seen = Vec::new();
        let finished = tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(event) = rx.recv().await {
                let done = matches!(event, PlayerEvent::Finished | PlayerEvent::Exited(_));
                seen.push(event);
                if done {
                    break;
                }
            }
        })
        .await;
        assert!(finished.is_ok(), "timed out; events: {seen:?}");

        let loaded = seen.iter().position(|e| *e == PlayerEvent::FileLoaded);
        assert!(loaded.is_some(), "{seen:?}");
        assert!(seen.contains(&PlayerEvent::Duration(3)), "{seen:?}");
        assert_eq!(seen.last(), Some(&PlayerEvent::Finished), "{seen:?}");
        // Started at 1s, so no position before that once the file is open.
        let positions: Vec<u64> = seen[loaded.unwrap()..]
            .iter()
            .filter_map(|e| match e {
                PlayerEvent::Position(s) => Some(*s),
                _ => None,
            })
            .collect();
        assert!(positions.iter().all(|&s| s >= 1), "{seen:?}");
        assert!(positions.contains(&2), "{seen:?}");

        // The speed is kept from one file to the next.
        player.set_speed(Speed::new(3.0).unwrap());
        for _ in 0..2 {
            player.play(wav.to_str().unwrap(), 0);
            let mut loaded = None;
            let finished = tokio::time::timeout(Duration::from_secs(15), async {
                while let Some(event) = rx.recv().await {
                    match event {
                        PlayerEvent::FileLoaded => loaded = Some(std::time::Instant::now()),
                        PlayerEvent::Finished => break,
                        PlayerEvent::Exited(err) => panic!("{err}"),
                        _ => {}
                    }
                }
            });
            finished.await.expect("timed out");
            let took = loaded.expect("never loaded").elapsed().as_secs_f64();
            assert!((0.5..2.5).contains(&took), "took {took}s for 3s at 3x");
        }
        let _ = std::fs::remove_file(&wav);
    }
}
