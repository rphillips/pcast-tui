//! Marking episodes as played or unplayed (`m`), from any list of episodes.
//!
//! It shows at once, and goes to the user's account as a `ProgressUpdate`, in
//! line with the positions saved while playing so that neither can undo the
//! other. If that fails it's taken back.

use std::collections::HashMap;
use std::time::Instant;

use super::archive::FRESH;
use super::playback::ProgressUpdate;
use super::{App, EpisodeLoad};
use pcast_tui::pocketcasts::{Episode, PlayingStatus};

#[derive(Default)]
pub(super) struct Played {
    /// Each episode's last status and position from here, and when.
    recent: HashMap<String, (PlayingStatus, u64, Instant)>,
    /// Why the last mark failed, until one succeeds.
    pub error: Option<String>,
}

impl Played {
    /// Whether an episode that isn't in any fetched list was played here.
    pub fn was_played(&self, episode_uuid: &str) -> bool {
        let recent = self.recent.get(episode_uuid);
        recent.is_some_and(|&(status, ..)| status == PlayingStatus::Played)
    }

    /// Make a fetched list reflect changes it may be too old to include.
    pub fn update_fetched<'a>(&self, episodes: impl Iterator<Item = &'a mut Episode>) {
        for episode in episodes {
            if let Some((status, played_up_to, at)) = self.recent.get(&episode.uuid)
                && at.elapsed() < FRESH
            {
                episode.status = *status;
                episode.played_up_to = *played_up_to;
            }
        }
    }
}

impl App {
    /// Mark an episode as played or unplayed. Like finishing it, marking it as
    /// played also takes it off Up Next, and out of the player.
    pub(super) fn set_played(&mut self, podcast_uuid: &str, episode_uuid: &str, played: bool) {
        let in_player = self
            .now_playing
            .as_ref()
            .filter(|np| np.episode_uuid == episode_uuid);
        let mut duration = in_player.and_then(|np| np.duration);
        if played {
            self.up_next_drop(episode_uuid);
            // Were it to go on without being queued, it'd soon be saved as in
            // progress again.
            if self.playing_uuid() == Some(episode_uuid) {
                self.save_progress();
                self.leave_current();
            }
        }

        let progress = self.up_next.progress.get(episode_uuid);
        let undo = match self.listed_episode(podcast_uuid, episode_uuid) {
            Some(episode) => {
                duration = episode.duration.or(duration);
                (episode.status, episode.played_up_to)
            }
            None => match progress.map_or(0, |p| p.played_up_to) {
                _ if self.played.was_played(episode_uuid) => (PlayingStatus::Played, 0),
                0 => (PlayingStatus::NotPlayed, 0),
                position => (PlayingStatus::InProgress, position),
            },
        };
        let duration = duration
            .or(progress.and_then(|p| p.duration))
            .unwrap_or_default();
        let (status, position) = match played {
            true => (PlayingStatus::Played, duration),
            false => (PlayingStatus::NotPlayed, 0),
        };
        self.show_progress_as(podcast_uuid, episode_uuid, status, position);
        self.progress_updates.push(ProgressUpdate {
            episode_uuid: episode_uuid.to_string(),
            podcast_uuid: podcast_uuid.to_string(),
            position,
            duration,
            status,
            undo: Some(undo),
        });
    }

    /// A mark was saved, or failed. `undo` is what it replaced.
    pub(super) fn apply_mark_result(
        &mut self,
        mark: &ProgressUpdate,
        undo: (PlayingStatus, u64),
        result: Result<(), String>,
    ) {
        let Err(err) = result else {
            self.played.error = None;
            return;
        };
        let kind = match mark.status {
            PlayingStatus::Played => "played",
            _ => "unplayed",
        };
        self.played.error = Some(format!("Marking as {kind} failed: {err}"));
        let later = self
            .progress_unconfirmed
            .iter_mut()
            .chain(&mut self.progress_updates)
            .find(|later| later.episode_uuid == mark.episode_uuid);
        match later {
            // It didn't replace this mark after all, but what was before.
            Some(later) => later.undo = later.undo.map(|_| undo),
            None => {
                let (status, position) = undo;
                self.show_progress_as(&mark.podcast_uuid, &mark.episode_uuid, status, position);
            }
        }
    }

    /// Set the status and position in every list that has the episode.
    pub(super) fn show_progress_as(
        &mut self,
        podcast_uuid: &str,
        episode_uuid: &str,
        status: PlayingStatus,
        position: u64,
    ) {
        let played_up_to = match status {
            PlayingStatus::InProgress => position,
            _ => 0,
        };
        let recent = (status, played_up_to, Instant::now());
        self.played.recent.insert(episode_uuid.to_string(), recent);

        let listed = match self.episodes.get_mut(podcast_uuid) {
            Some(EpisodeLoad::Loaded(episodes)) => episodes.as_mut_slice(),
            _ => &mut [],
        };
        let released = self.new_releases.list.iter_mut().flatten();
        for ep in listed
            .iter_mut()
            .chain(released.map(|release| &mut release.episode))
            .filter(|ep| ep.uuid == episode_uuid)
        {
            ep.status = status;
            ep.played_up_to = played_up_to;
        }
        if let Some(progress) = self.up_next.progress.get_mut(episode_uuid) {
            progress.played_up_to = played_up_to;
        }
        if let Some(podcast) = self.podcast_by_latest(podcast_uuid, episode_uuid) {
            podcast.set_latest_status(status);
        }
    }

    /// What the fetched lists say about an episode.
    pub(super) fn listed_episode(
        &self,
        podcast_uuid: &str,
        episode_uuid: &str,
    ) -> Option<&Episode> {
        let listed = match self.episodes.get(podcast_uuid) {
            Some(EpisodeLoad::Loaded(episodes)) => episodes.as_slice(),
            _ => &[],
        };
        let released = self.new_releases.list.iter().flatten();
        listed
            .iter()
            .chain(released.map(|release| &release.episode))
            .find(|episode| episode.uuid == episode_uuid)
    }
}
