//! Audio playback behind a backend-agnostic interface.
//!
//! The app sends commands through `AudioBackend` and receives `PlayerEvent`s
//! on a channel, so it doesn't know which backend is playing. `start` picks
//! the backend named by `BackendKind`.
//!
//! Every backend keeps the same event contract:
//! - after `play`, `FileLoaded` once the new file is open, then `Duration`
//!   and `Position` updates (at most one `Position` per whole second);
//! - a `Position` at the new place after `skip`;
//! - `Paused` whenever the pause state changes, including the unpause that
//!   `play` implies;
//! - `Finished` when a file plays to the end, `Failed` when it can't be
//!   played (the backend stays usable);
//! - `Exited` only when the backend itself is gone; its message should name
//!   the backend. After `Exited` the backend is dropped and started afresh on
//!   the next play.

mod mpv;
#[cfg(any(
    windows,
    target_os = "macos",
    all(target_os = "linux", not(target_env = "musl"))
))]
mod native;

use std::fmt;

use clap::ValueEnum;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    Paused(bool),
    /// Playback position in whole seconds.
    Position(u64),
    /// Length of the current file in seconds.
    Duration(u64),
    /// A file started playing.
    FileLoaded,
    /// The current file played to the end.
    Finished,
    /// The current file couldn't be played.
    Failed(String),
    /// The backend exited or the connection to it was lost.
    Exited(String),
}

/// Commands to an audio backend. They don't wait for the backend: results
/// and errors arrive as `PlayerEvent`s.
pub trait AudioBackend: Send {
    /// Play `url`, replacing whatever is playing, starting `start_at`
    /// seconds in, unpaused.
    fn play(&self, url: &str, start_at: u64);
    fn toggle_pause(&self);
    /// Move by `secs` in the current file, which stays paused if it was.
    /// Going past the end finishes it.
    fn skip(&self, secs: i64);
}

/// Which backend plays audio, chosen with `--audio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum BackendKind {
    /// An mpv child process, controlled over its JSON IPC socket.
    #[default]
    Mpv,
    /// Decoding and audio output inside this process.
    // The static (musl) builds only support mpv.
    #[cfg(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", not(target_env = "musl"))
    ))]
    Native,
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The name `--audio` takes.
        let value = self.to_possible_value().expect("no variant is skipped");
        f.write_str(value.get_name())
    }
}

/// Start the backend `kind`, from within the tokio runtime. Fails right away
/// if it can't be started (e.g. mpv isn't installed); later problems arrive
/// as `PlayerEvent::Exited`.
pub fn start(
    kind: BackendKind,
    events: UnboundedSender<PlayerEvent>,
) -> anyhow::Result<Box<dyn AudioBackend>> {
    match kind {
        BackendKind::Mpv => Ok(Box::new(mpv::MpvPlayer::start(events)?)),
        #[cfg(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", not(target_env = "musl"))
        ))]
        BackendKind::Native => Ok(Box::new(native::NativePlayer::start(events)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_names() {
        for kind in BackendKind::value_variants() {
            let name = kind.to_string();
            assert_eq!(BackendKind::from_str(&name, false), Ok(*kind));
        }
        assert_eq!(BackendKind::Mpv.to_string(), "mpv");
        assert_eq!(BackendKind::default(), BackendKind::Mpv);
        // The static builds only have mpv.
        assert_eq!(
            BackendKind::from_str("native", false).is_ok(),
            cfg!(any(
                windows,
                target_os = "macos",
                all(target_os = "linux", not(target_env = "musl"))
            ))
        );
    }
}
