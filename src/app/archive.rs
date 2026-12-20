//! Archiving (`a`), from any list of episodes.
//!
//! It shows at once, and the run loop hands it to `archive_worker` to save to
//! the user's account. If that fails it's taken back.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::{App, EpisodeLoad};
use pcast_tui::pocketcasts::{Client, Episode};

/// How long a change outranks what a fetched list says, as the server may
/// have put that together before the change.
pub(super) const FRESH: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ArchiveUpdate {
    pub episode_uuid: String,
    pub podcast_uuid: String,
    pub archived: bool,
}

#[derive(Default)]
pub(super) struct Archive {
    /// Changes for the run loop to send.
    pub unsent: Vec<ArchiveUpdate>,
    /// Changes sent but not yet confirmed, oldest first.
    pub unconfirmed: Vec<ArchiveUpdate>,
    /// What was last chosen for an episode, and when.
    recent: HashMap<String, (bool, Instant)>,
    /// Why the last change failed, until one succeeds.
    pub error: Option<String>,
}

impl Archive {
    /// Whether an episode that isn't in any fetched list was archived here.
    pub fn was_archived(&self, episode_uuid: &str) -> bool {
        let recent = self.recent.get(episode_uuid);
        recent.is_some_and(|&(archived, _)| archived)
    }

    /// Make a fetched list reflect changes it may be too old to include.
    pub fn update_fetched<'a>(&self, episodes: impl Iterator<Item = &'a mut Episode>) {
        for episode in episodes {
            if let Some((archived, at)) = self.recent.get(&episode.uuid)
                && at.elapsed() < FRESH
            {
                episode.archived = *archived;
            }
        }
    }
}

pub(super) async fn send_archive(client: &Client, update: &ArchiveUpdate) -> Result<(), String> {
    client
        .set_archived(&update.episode_uuid, &update.podcast_uuid, update.archived)
        .await
        .map_err(|e| e.to_string())
}

/// Send changes one at a time, so that the last one for an episode wins.
pub(super) async fn archive_worker(
    client: Arc<Client>,
    mut updates: UnboundedReceiver<ArchiveUpdate>,
    results: UnboundedSender<Result<(), String>>,
) {
    while let Some(update) = updates.recv().await {
        if results.send(send_archive(&client, &update).await).is_err() {
            break;
        }
    }
}

impl App {
    /// Archive or unarchive an episode. Like the official apps, archiving
    /// also takes it off Up Next.
    pub(super) fn set_archived(&mut self, podcast_uuid: &str, episode_uuid: &str, archived: bool) {
        if archived {
            self.up_next_drop(episode_uuid);
        }
        self.archive
            .recent
            .insert(episode_uuid.to_string(), (archived, Instant::now()));
        self.show_archived_as(podcast_uuid, episode_uuid, archived);
        self.archive.unsent.push(ArchiveUpdate {
            episode_uuid: episode_uuid.to_string(),
            podcast_uuid: podcast_uuid.to_string(),
            archived,
        });
    }

    /// The oldest unconfirmed change was saved, or failed.
    pub(super) fn apply_archive_result(&mut self, result: Result<(), String>) {
        if self.archive.unconfirmed.is_empty() {
            return;
        }
        let update = self.archive.unconfirmed.remove(0);
        let Err(err) = result else {
            self.archive.error = None;
            return;
        };
        self.archive.error = Some(err);
        let changed_since = self
            .archive
            .unconfirmed
            .iter()
            .chain(&self.archive.unsent)
            .any(|later| later.episode_uuid == update.episode_uuid);
        if !changed_since {
            self.archive.recent.remove(&update.episode_uuid);
            self.show_archived_as(&update.podcast_uuid, &update.episode_uuid, !update.archived);
        }
    }

    /// Set the state in every list that has the episode, keeping the same
    /// episodes selected, or the ones that take their place.
    fn show_archived_as(&mut self, podcast_uuid: &str, episode_uuid: &str, archived: bool) {
        let episode = self.selected_episode().map(|e| e.uuid.clone());
        let release = self.selected_release().map(|r| r.episode.uuid.clone());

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
            ep.archived = archived;
        }

        if let Some(podcast) = self.podcast_by_latest(podcast_uuid, episode_uuid) {
            podcast.last_episode_archived = Some(archived);
        }

        let visible = self.visible_episodes();
        let last = visible.len().saturating_sub(1);
        let position = visible
            .iter()
            .position(|e| Some(&e.uuid) == episode.as_ref());
        if let Some(screen) = &mut self.episode_screen {
            screen.selected = position.unwrap_or(screen.selected).min(last);
        }
        self.select_release(release.as_deref());
    }

    /// Why an episode couldn't be archived or marked, for the footer.
    pub(super) fn change_warning(&self) -> Option<String> {
        let archive = self.archive.error.as_ref();
        let played = self.played.error.as_ref();
        archive
            .map(|err| format!(" ⚠ Archiving failed: {err}"))
            .or(played.map(|err| format!(" ⚠ {err}")))
    }

    /// What went wrong saving to the user's account, for the footer.
    pub(super) fn save_warning(&self) -> Option<String> {
        let up_next = self.up_next.error.as_ref();
        self.change_warning()
            .or(up_next.map(|err| format!(" ⚠ Up Next not synced: {err}")))
    }
}
