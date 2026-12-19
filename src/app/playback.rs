//! Now-playing state, play/pause handling and the now-playing bar.
//!
//! The app never talks to the player or the API directly: it queues
//! `PlayerRequest`s and `ProgressUpdate`s that the run loop carries out, and
//! receives `PlayerEvent`s back. That keeps the UI state testable without a
//! real player or account.
//!
//! The current episode is the top of the Up Next queue. On startup it's
//! shown "ready" without playing; when an episode finishes it's removed from
//! Up Next and the next one starts.
//!
//! Progress is saved to Pocket Casts every `SYNC_INTERVAL_SECS` of playback,
//! on pause, when switching episodes, when an episode finishes, if the player dies,
//! and on quit.

use std::sync::Arc;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    symbols,
    text::{Line, Span},
    widgets::LineGauge,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::{App, EpisodeLoad};
use crate::player::{PlayerEvent, Speed};
use pcast_tui::pocketcasts::{Client, Episode, PlayingStatus, UpNextEpisode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PlayerRequest {
    Play {
        url: String,
        start_at: u64,
    },
    TogglePause,
    /// Move by this many seconds.
    Skip(i64),
    SetSpeed(Speed),
}

pub(super) const SKIP_AHEAD_SECS: i64 = 30;
pub(super) const SKIP_BACK_SECS: i64 = -10;

/// Save progress after this much playback since the last save.
const SYNC_INTERVAL_SECS: u64 = 30;

/// An episode position/status to save to the user's Pocket Casts account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProgressUpdate {
    pub episode_uuid: String,
    pub podcast_uuid: String,
    pub position: u64,
    pub duration: u64,
    pub status: PlayingStatus,
}

pub(super) async fn send_progress(client: &Client, update: &ProgressUpdate) -> Result<(), String> {
    client
        .update_episode_progress(
            &update.episode_uuid,
            &update.podcast_uuid,
            update.position,
            update.duration,
            update.status,
        )
        .await
        .map_err(|e| e.to_string())
}

/// Save positions one at a time, so that an older one can't arrive last and
/// undo a newer one.
pub(super) async fn progress_worker(
    client: Arc<Client>,
    mut updates: UnboundedReceiver<ProgressUpdate>,
    results: UnboundedSender<Result<(), String>>,
) {
    while let Some(update) = updates.recv().await {
        if results.send(send_progress(&client, &update).await).is_err() {
            break;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PlayState {
    /// Looking up the episode's audio URL and saved position.
    Preparing,
    /// Shown in the bar but not started; Space starts it.
    Ready,
    /// Waiting for the player to open the file.
    Loading,
    Playing,
    Finished,
    Failed(String),
}

impl PlayState {
    /// The episode is the current one, whether or not audio is running.
    fn is_current(&self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::Ready | Self::Loading | Self::Playing
        )
    }
}

pub(super) struct NowPlaying {
    pub podcast_uuid: String,
    pub podcast_title: String,
    pub episode_uuid: String,
    pub title: String,
    pub url: Option<String>,
    pub state: PlayState,
    pub paused: bool,
    /// Start playing as soon as preparation finishes.
    pub autoplay: bool,
    /// Seconds.
    pub position: u64,
    pub duration: Option<u64>,
    /// Position at the last progress save, in seconds.
    pub last_synced: u64,
    /// Whether the episode has been saved as played.
    pub finish_saved: bool,
    /// Skips the player hasn't reported a new position for.
    pub pending_skips: u32,
}

/// Where a played-before episode should pick up from.
fn resume_point(episode: &Episode) -> u64 {
    match episode.status {
        PlayingStatus::InProgress => episode.played_up_to,
        _ => 0,
    }
}

pub(super) fn up_next_episode(podcast_uuid: &str, episode: &Episode) -> UpNextEpisode {
    UpNextEpisode {
        uuid: episode.uuid.clone(),
        title: Some(episode.title.clone()),
        url: episode.url.clone(),
        podcast: Some(podcast_uuid.to_string()),
        published: episode.published.clone(),
    }
}

impl App {
    pub(super) fn podcast_title(&self, podcast_uuid: &str) -> String {
        self.podcast_index
            .get(podcast_uuid)
            .map(|&i| self.podcasts[i].podcast.title.clone())
            .unwrap_or_default()
    }

    /// Play an episode from a list of them: it goes to the top of
    /// Up Next and starts. If it's already the current episode, resume it.
    pub(super) fn play_episode(
        &mut self,
        podcast_uuid: &str,
        podcast_title: &str,
        episode: &Episode,
    ) {
        if let Some(np) = &self.now_playing
            && np.episode_uuid == episode.uuid
            && np.state.is_current()
        {
            if np.state == PlayState::Ready || np.paused {
                self.toggle_pause();
            }
            return;
        }

        // Save how far we got in whatever was playing before.
        self.save_progress();

        self.up_next_play_now(up_next_episode(podcast_uuid, episode));

        let position = resume_point(episode);
        self.now_playing = Some(NowPlaying {
            podcast_title: podcast_title.to_string(),
            podcast_uuid: podcast_uuid.to_string(),
            episode_uuid: episode.uuid.clone(),
            title: episode.title.clone(),
            url: episode.url.clone(),
            state: PlayState::Ready,
            paused: false,
            autoplay: true,
            position,
            duration: episode.duration,
            last_synced: position,
            finish_saved: false,
            pending_skips: 0,
        });
        self.start_playback();
    }

    /// Make an Up Next episode the current one. Its audio URL and saved
    /// position come from the podcast's episode list, fetched if needed.
    pub(super) fn prepare_now_playing(&mut self, episode: &UpNextEpisode, autoplay: bool) {
        let podcast_uuid = episode.podcast.clone().unwrap_or_default();
        self.now_playing = Some(NowPlaying {
            podcast_title: self.podcast_title(&podcast_uuid),
            podcast_uuid: podcast_uuid.clone(),
            episode_uuid: episode.uuid.clone(),
            title: episode
                .title
                .clone()
                .unwrap_or_else(|| "Untitled episode".into()),
            url: episode.url.clone(),
            state: PlayState::Preparing,
            paused: false,
            autoplay,
            position: 0,
            duration: None,
            last_synced: 0,
            finish_saved: false,
            pending_skips: 0,
        });

        // Prefer a fetched episode list (it has any progress saved this
        // session), then the saved position from Up Next itself; fetch the
        // podcast's episodes only if neither is available.
        match self.episodes.get(&podcast_uuid) {
            Some(EpisodeLoad::Loaded(_)) => self.resolve_now_playing(&podcast_uuid),
            Some(EpisodeLoad::Loading) => {} // resolved when the fetch lands
            _ if podcast_uuid.is_empty() || self.up_next.progress.contains_key(&episode.uuid) => {
                self.resolve_now_playing(&podcast_uuid)
            }
            _ => self.request_episodes(&podcast_uuid),
        }
    }

    /// Finish preparing the current episode from its podcast's episode list
    /// (or from the Up Next data alone if that isn't available).
    pub(super) fn resolve_now_playing(&mut self, podcast_uuid: &str) {
        let Some(np) = &mut self.now_playing else {
            return;
        };
        if np.state != PlayState::Preparing || np.podcast_uuid != podcast_uuid {
            return;
        }
        let episode = match self.episodes.get(podcast_uuid) {
            Some(EpisodeLoad::Loaded(eps)) => eps.iter().find(|e| e.uuid == np.episode_uuid),
            _ => None,
        };
        if let Some(ep) = episode {
            np.url = ep.url.clone().or(np.url.take());
            np.duration = ep.duration;
            np.position = resume_point(ep);
        } else if let Some(progress) = self.up_next.progress.get(&np.episode_uuid) {
            np.duration = progress.duration;
            np.position = progress.played_up_to;
        }
        np.last_synced = np.position;
        np.state = PlayState::Ready;
        if np.autoplay {
            self.start_playback();
        }
    }

    /// Start the current (ready) episode in the player.
    fn start_playback(&mut self) {
        let Some(np) = &mut self.now_playing else {
            return;
        };
        if np.state != PlayState::Ready {
            return;
        }
        match &np.url {
            Some(url) => {
                self.player_requests.push(PlayerRequest::Play {
                    url: url.clone(),
                    start_at: np.position,
                });
                np.state = PlayState::Loading;
                np.paused = false;
            }
            None => np.state = PlayState::Failed("episode has no audio URL".into()),
        }
    }

    /// Space: start the current episode, or pause/resume it.
    pub(super) fn toggle_pause(&mut self) {
        let Some(np) = &mut self.now_playing else {
            return;
        };
        match np.state {
            PlayState::Preparing => np.autoplay = !np.autoplay,
            PlayState::Ready => self.start_playback(),
            PlayState::Playing | PlayState::Loading => {
                self.player_requests.push(PlayerRequest::TogglePause);
            }
            PlayState::Finished | PlayState::Failed(_) => {}
        }
    }

    /// Move by `secs` in the current episode, or if it hasn't started, move
    /// where it will.
    pub(super) fn skip(&mut self, secs: i64) {
        let Some(np) = &mut self.now_playing else {
            return;
        };
        match np.state {
            PlayState::Playing => {
                np.pending_skips += 1;
                self.player_requests.push(PlayerRequest::Skip(secs));
            }
            PlayState::Ready => {
                let last = np.duration.map_or(u64::MAX, |d| d.saturating_sub(1));
                np.position = np.position.saturating_add_signed(secs).min(last);
            }
            _ => {}
        }
    }

    /// Play this and later episodes at another speed.
    pub(super) fn set_speed(&mut self, speed: Speed) {
        if speed != self.speed {
            self.speed = speed;
            self.player_requests.push(PlayerRequest::SetSpeed(speed));
        }
    }

    /// Clear the current episode, silencing the player. Returns whether it
    /// was playing, or about to.
    pub(super) fn stop_now_playing(&mut self) -> bool {
        let Some(np) = self.now_playing.take() else {
            return false;
        };
        match np.state {
            PlayState::Loading | PlayState::Playing if !np.paused => {
                // The next episode to play replaces it in the player.
                self.player_requests.push(PlayerRequest::TogglePause);
                true
            }
            PlayState::Preparing => np.autoplay,
            _ => false,
        }
    }

    /// The player couldn't be started or has gone away.
    pub(super) fn player_failed(&mut self, message: String) {
        if let Some(np) = &mut self.now_playing {
            np.state = PlayState::Failed(message);
        }
    }

    pub(super) fn apply_player_event(&mut self, event: PlayerEvent) {
        let Some(np) = &mut self.now_playing else {
            return;
        };
        // Only Loading/Playing episodes are in the player; anything else is
        // stale.
        if !matches!(np.state, PlayState::Loading | PlayState::Playing) {
            return;
        }
        match event {
            PlayerEvent::Paused(paused) => {
                np.paused = paused;
                if paused {
                    self.save_progress();
                }
            }
            // Until the new file is open, position/duration updates still
            // describe the previous one.
            PlayerEvent::Position(_) | PlayerEvent::Duration(_)
                if np.state == PlayState::Loading => {}
            PlayerEvent::Position(secs) => {
                if np.pending_skips > 0 && secs.abs_diff(np.position) > 2 {
                    // Skipping isn't playback: keep the time played since
                    // the last save, so that it doesn't cause one each time.
                    np.pending_skips -= 1;
                    let unsaved = np.position.saturating_sub(np.last_synced);
                    np.last_synced = secs.saturating_sub(unsaved);
                }
                np.position = secs;
                if secs.abs_diff(np.last_synced) >= SYNC_INTERVAL_SECS {
                    self.save_progress();
                }
            }
            PlayerEvent::Duration(secs) => np.duration = Some(secs),
            PlayerEvent::FileLoaded => np.state = PlayState::Playing,
            PlayerEvent::Finished => {
                np.state = PlayState::Finished;
                self.save_progress();
                self.advance_up_next();
            }
            PlayerEvent::Failed(message) => {
                // It may have failed partway, e.g. when the network went.
                self.save_progress();
                self.player_failed(message);
            }
            PlayerEvent::Exited(message) => {
                self.save_progress();
                if let Some(np) = &mut self.now_playing {
                    np.state = PlayState::Failed(format!("player stopped: {message}"));
                }
            }
        }
    }

    /// The current episode finished: take it off Up Next and start the next.
    fn advance_up_next(&mut self) {
        let Some(np) = &self.now_playing else {
            return;
        };
        let finished = np.episode_uuid.clone();
        self.up_next_remove(&finished);
        if let Some(next) = self.up_next_list().first().cloned() {
            self.prepare_now_playing(&next, true);
        }
    }

    /// Record the current episode's position, or that it finished: in the
    /// cached episode list (so the table and resume point reflect it) and as
    /// a `ProgressUpdate` for the user's Pocket Casts account.
    pub(super) fn save_progress(&mut self) {
        let Some(np) = &mut self.now_playing else {
            return;
        };
        let (status, position) = match np.state {
            PlayState::Finished if np.finish_saved => return,
            PlayState::Finished => (PlayingStatus::Played, np.duration.unwrap_or(np.position)),
            PlayState::Playing if np.position > 0 => (PlayingStatus::InProgress, np.position),
            _ => return,
        };
        np.last_synced = np.position;
        np.finish_saved = status == PlayingStatus::Played;

        let listed = match self.episodes.get_mut(&np.podcast_uuid) {
            Some(EpisodeLoad::Loaded(episodes)) => episodes.as_mut_slice(),
            _ => &mut [],
        };
        let released = self.new_releases.list.iter_mut().flatten();
        for ep in listed
            .iter_mut()
            .chain(released.map(|release| &mut release.episode))
            .filter(|ep| ep.uuid == np.episode_uuid)
        {
            ep.status = status;
            ep.played_up_to = if status == PlayingStatus::Played {
                0
            } else {
                position
            };
        }

        if let Some(progress) = self.up_next.progress.get_mut(&np.episode_uuid) {
            progress.played_up_to = if status == PlayingStatus::Played {
                0
            } else {
                position
            };
        }

        let update = ProgressUpdate {
            episode_uuid: np.episode_uuid.clone(),
            podcast_uuid: np.podcast_uuid.clone(),
            position,
            duration: np.duration.unwrap_or(0),
            status,
        };
        if let Some(podcast) = self.podcast_by_latest(&update.podcast_uuid, &update.episode_uuid) {
            podcast.set_latest_status(status);
        }
        self.progress_updates.push(update);
    }

    /// Progress that hasn't been confirmed as saved: the last of each episode.
    pub(super) fn unfinished_saves(&mut self) -> Vec<ProgressUpdate> {
        let mut saves: Vec<ProgressUpdate> = Vec::new();
        let sent = self.progress_unconfirmed.drain(..);
        for update in sent.chain(self.progress_updates.drain(..)) {
            saves.retain(|save| save.episode_uuid != update.episode_uuid);
            saves.push(update);
        }
        saves
    }

    /// The result of the oldest save that was still waiting for one.
    pub(super) fn apply_sync_result(&mut self, result: Result<(), String>) {
        self.progress_unconfirmed.pop_front();
        self.sync_error = result.err();
    }

    /// The current episode's uuid, whether or not it's playing yet.
    pub(super) fn playing_uuid(&self) -> Option<&str> {
        self.now_playing
            .as_ref()
            .filter(|np| np.state.is_current())
            .map(|np| np.episode_uuid.as_str())
    }

    pub(super) fn render_now_playing(&self, f: &mut Frame, area: Rect) {
        let Some(np) = &self.now_playing else {
            return;
        };

        let (icon, status) = match &np.state {
            PlayState::Preparing | PlayState::Loading => ("…".yellow(), None),
            PlayState::Ready => ("⏵".dark_gray(), Some("· Space to play".dark_gray())),
            PlayState::Playing if np.paused => ("⏸".yellow(), Some("paused".dark_gray())),
            PlayState::Playing => ("▶".green(), None),
            PlayState::Finished => ("✓".dark_gray(), Some("finished".dark_gray())),
            PlayState::Failed(msg) => ("✗".red(), Some(msg.to_string().red())),
        };

        let speed = match self.speed {
            Speed::NORMAL => String::new(),
            speed => format!(" {speed} "),
        };
        let time = match np.duration {
            Some(d) => format!(" {} / {} ", fmt_clock(np.position), fmt_clock(d)),
            None => format!(" {} ", fmt_clock(np.position)),
        };
        let waiting = match np.state {
            PlayState::Ready => true,
            PlayState::Preparing => !np.autoplay,
            _ => false,
        };
        // Until it starts, the text needs the space more.
        let show_gauge = np.state.is_current() && area.width >= if waiting { 120 } else { 80 };

        let [info, gauge, clock] = Layout::horizontal([
            Constraint::Percentage(if show_gauge { 55 } else { 100 }),
            Constraint::Fill(1),
            Constraint::Length((speed.len() + time.len()) as u16),
        ])
        .areas(area);

        let mut spans = vec![Span::raw(" "), icon, Span::raw(" ")];
        if waiting {
            // What Space would start, whatever is selected above.
            spans.push("Up Next: ".dark_gray());
        }
        let used: usize = spans.iter().chain(&status).map(Span::width).sum();
        let room = usize::from(info.width).saturating_sub(used + 1);
        if waiting && status.is_some() && np.title.chars().count() > room {
            spans.push(super::truncate(&np.title, room).bold());
        } else {
            spans.push(np.title.as_str().bold());
            let podcast = format!(" — {}", np.podcast_title);
            let fits = np.title.chars().count() + podcast.chars().count() <= room;
            if !np.podcast_title.is_empty() && (fits || !waiting) {
                spans.push(podcast.dark_gray());
            }
        }
        if let Some(status) = status {
            spans.push(Span::raw(" "));
            spans.push(status);
        }
        if let Some(err) = &self.sync_error {
            spans.push(format!("  ⚠ progress not saved: {err}").red());
        }
        f.render_widget(Line::from(spans), info);
        if show_gauge {
            let ratio = match np.duration {
                Some(d) if d > 0 => (np.position as f64 / d as f64).clamp(0.0, 1.0),
                _ => 0.0,
            };
            f.render_widget(
                LineGauge::default()
                    .ratio(ratio)
                    .label("")
                    .filled_symbol(symbols::line::THICK_HORIZONTAL)
                    .filled_style(Style::new().fg(Color::Yellow))
                    .unfilled_style(Style::new().fg(Color::DarkGray)),
                gauge,
            );
        }
        if !matches!(np.state, PlayState::Failed(_)) {
            let spans = vec![speed.yellow(), time.dark_gray()];
            f.render_widget(Line::from(spans), clock);
        }
    }
}

/// "4:05" or "1:02:03".
pub(super) fn fmt_clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock() {
        assert_eq!(fmt_clock(0), "0:00");
        assert_eq!(fmt_clock(245), "4:05");
        assert_eq!(fmt_clock(3723), "1:02:03");
    }
}
